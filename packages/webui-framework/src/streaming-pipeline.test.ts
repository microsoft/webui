// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { beforeEach, describe, test } from 'node:test';
import { MAX_MARKER_SCAN_NODES } from './streaming-dom.js';
import { resumeStreamingRoot } from './streaming-mode.js';

/**
 * Coordinator pipeline tests.
 *
 * `streaming.ts` drives real DOM APIs (comment/element traversal and
 * `customElements`) that jsdom would normally provide, but this package's
 * unit tests run under `node --test`
 * with no browser and no added dependencies. So this file hand-rolls a
 * minimal DOM — just the handful of node properties the coordinator reads —
 * and installs it as globals before importing the module, mirroring the
 * dynamic-import-after-mock pattern used by the other tests here.
 *
 * The coordinator keeps its queue/halt/sequence state in module singletons,
 * so `__resetStreamingCoordinatorForTests()` runs before every test.
 */

// ── Minimal DOM node model ───────────────────────────────────────────

const ACTIVATE = Symbol.for('microsoft.webui.boundaryActivate');
const ABANDON = Symbol.for('microsoft.webui.boundaryAbandon');

interface FakeNode {
  nodeType: number;
  parentNode: FakeNode | null;
  firstChild: FakeNode | null;
  nextSibling: FakeNode | null;
  previousSibling: FakeNode | null;
  remove(): void;
  readonly previousElementSibling: FakeNode | null;
  readonly nextElementSibling: FakeNode | null;
}

interface FakeElement extends FakeNode {
  tagName: string;
  shadowRoot: FakeNode | null;
  readonly isConnected: boolean;
  hasAttribute(name: string): boolean;
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
  readonly textContent: string;
  setState?: (state: Record<string, unknown>) => void;
  [ACTIVATE]?: (
    state?: Record<string, unknown>,
    bypassAncestor?: FakeElement,
  ) => number;
  [ABANDON]?: () => void;
}

let elementRegistry: FakeElement[] = [];

function detach(node: FakeNode): void {
  const parent = node.parentNode;
  const prev = node.previousSibling;
  const next = node.nextSibling;
  if (prev) prev.nextSibling = next;
  if (next) next.previousSibling = prev;
  if (parent && parent.firstChild === node) parent.firstChild = next;
  node.parentNode = null;
  node.previousSibling = null;
  node.nextSibling = null;
}

function addSiblingGetters(node: FakeNode): void {
  Object.defineProperty(node, 'firstElementChild', {
    get(): FakeNode | null {
      let n = node.firstChild;
      while (n && n.nodeType !== 1) n = n.nextSibling;
      return n ?? null;
    },
    configurable: true,
  });
  Object.defineProperty(node, 'previousElementSibling', {
    get(): FakeNode | null {
      let n = node.previousSibling;
      while (n && n.nodeType !== 1) n = n.previousSibling;
      return n ?? null;
    },
    configurable: true,
  });
  Object.defineProperty(node, 'nextElementSibling', {
    get(): FakeNode | null {
      let n = node.nextSibling;
      while (n && n.nodeType !== 1) n = n.nextSibling;
      return n ?? null;
    },
    configurable: true,
  });
}

function comment(data: string): FakeNode & { data: string } {
  const node = {
    nodeType: 8,
    data,
    parentNode: null,
    firstChild: null,
    nextSibling: null,
    previousSibling: null,
    remove(): void {
      detach(node);
    },
  } as FakeNode & { data: string };
  addSiblingGetters(node);
  return node;
}

interface ElementSpec {
  attrs?: Record<string, string>;
  text?: string;
  hook?: (
    state?: Record<string, unknown>,
    bypassAncestor?: FakeElement,
  ) => void | number;
  activationOutcome?: number;
  abandon?: () => void;
  children?: Array<FakeNode>;
  shadowChildren?: Array<FakeNode>;
  setState?: (state: Record<string, unknown>) => void;
}

function element(tagName: string, spec: ElementSpec = {}): FakeElement {
  const attrs = { ...(spec.attrs ?? {}) };
  const node = {
    nodeType: 1,
    tagName: tagName.toUpperCase(),
    parentNode: null,
    firstChild: null,
    nextSibling: null,
    previousSibling: null,
    shadowRoot: null,
    _children: spec.children ?? [],
    hasAttribute(name: string): boolean {
      return Object.prototype.hasOwnProperty.call(attrs, name);
    },
    getAttribute(name: string): string | null {
      return Object.prototype.hasOwnProperty.call(attrs, name)
        ? attrs[name]
        : null;
    },
    setAttribute(name: string, value: string): void {
      attrs[name] = value;
    },
    removeAttribute(name: string): void {
      delete attrs[name];
    },
    get textContent(): string {
      return spec.text ?? '';
    },
    get isConnected(): boolean {
      return node.parentNode !== null;
    },
    remove(): void {
      detach(node);
    },
  } as unknown as FakeElement & { _children: FakeNode[] };
  addSiblingGetters(node);
  if (spec.hook) {
    node[ACTIVATE] = (state, bypassAncestor?: FakeElement) => {
      const outcome = spec.hook!(state, bypassAncestor);
      return typeof outcome === 'number'
        ? outcome
        : spec.activationOutcome ?? ACTIVATION_ACTIVATED;
    };
  }
  if (spec.abandon) node[ABANDON] = spec.abandon;
  if (spec.setState) node.setState = spec.setState;
  if (spec.shadowChildren) {
    const shadowRoot = {
      nodeType: 11,
      host: node,
      parentNode: null,
      firstChild: null,
      nextSibling: null,
      previousSibling: null,
      remove(): void {
        /* shadow roots are not removable boundary scaffolding */
      },
    } as unknown as FakeNode;
    addSiblingGetters(shadowRoot);
    link(shadowRoot, spec.shadowChildren);
    node.shadowRoot = shadowRoot;
  }
  elementRegistry.push(node);
  return node;
}

/** Link a flat list of children under `parent`, recursively linking any
 *  element's own `_children` and setting its `firstChild`. */
function link(parent: FakeNode, nodes: FakeNode[]): void {
  parent.firstChild = nodes[0] ?? null;
  for (let i = 0; i < nodes.length; i++) {
    const n = nodes[i] as FakeNode & { _children?: FakeNode[] };
    n.parentNode = parent;
    n.previousSibling = nodes[i - 1] ?? null;
    n.nextSibling = nodes[i + 1] ?? null;
    if (n._children && n._children.length) link(n, n._children);
  }
}

function body(): FakeNode {
  return {
    nodeType: 1,
    parentNode: null,
    firstChild: null,
    nextSibling: null,
    previousSibling: null,
    remove(): void {
      /* body is never removed */
    },
  } as unknown as FakeNode;
}

// ── Custom-element + document fakes ──────────────────────────────────

let definedTags: Map<string, unknown>;
let whenDefinedResolvers: Map<string, () => void>;
let whenDefinedCalls: Map<string, number>;
let upgradeCalls: Map<string, number>;
let dispatchedEvents: Array<{ type: string; detail?: unknown }>;
let documentListeners: Map<string, Array<{ handler: () => void; once: boolean }>>;
let documentWalkCalls: number;

function installGlobals(): void {
  definedTags = new Map();
  whenDefinedResolvers = new Map();
  whenDefinedCalls = new Map();
  upgradeCalls = new Map();
  dispatchedEvents = [];
  documentListeners = new Map();
  documentWalkCalls = 0;

  const win = {
    __webui: {} as Record<string, unknown>,
    __WEBUI_STREAMING_DEBUG__: false,
    dispatchEvent(event: { type: string; detail?: unknown }): boolean {
      dispatchedEvents.push(event);
      return true;
    },
  };

  const customElementsFake = {
    get(tag: string): unknown {
      return definedTags.get(tag);
    },
    define(tag: string, ctor: unknown): void {
      definedTags.set(tag, ctor);
    },
    whenDefined(tag: string): Promise<void> {
      whenDefinedCalls.set(tag, (whenDefinedCalls.get(tag) ?? 0) + 1);
      return new Promise<void>((resolve) => {
        whenDefinedResolvers.set(tag, resolve);
      });
    },
    upgrade(root: FakeElement): void {
      const tag = root.tagName.toLowerCase();
      upgradeCalls.set(tag, (upgradeCalls.get(tag) ?? 0) + 1);
      if (root[ACTIVATE]) return;
      const ctor = definedTags.get(tag) as { prototype?: { [ACTIVATE]?: (state?: Record<string, unknown>) => number } } | undefined;
      const hook = ctor?.prototype?.[ACTIVATE];
      if (hook) root[ACTIVATE] = hook;
    },
  };

  const documentFake = {
    readyState: 'loading',
    getElementsByTagName(tag: string): FakeElement[] {
      documentWalkCalls++;
      const upper = tag.toUpperCase();
      return elementRegistry.filter((el) =>
        (upper === '*' || el.tagName === upper) && el.parentNode !== null
      );
    },
    addEventListener(type: string, handler: () => void, opts?: { once?: boolean }): void {
      const list = documentListeners.get(type) ?? [];
      list.push({ handler, once: opts?.once === true });
      documentListeners.set(type, list);
    },
  };

  class FakeEvent {
    type: string;
    constructor(type: string) {
      this.type = type;
    }
  }
  class FakeCustomEvent {
    type: string;
    detail: unknown;
    constructor(type: string, init?: { detail?: unknown }) {
      this.type = type;
      this.detail = init?.detail;
    }
  }

  define('window', win);
  define('customElements', customElementsFake);
  define('document', documentFake);
  define('Event', FakeEvent);
  define('CustomEvent', FakeCustomEvent);
  define('HTMLElement', class HTMLElement {});
}

function define(name: string, value: unknown): void {
  Object.defineProperty(globalThis, name, { value, configurable: true, writable: true });
}

/** Resolve a tag's `whenDefined` promise, as `customElements.define` would. */
function defineTag(
  tag: string,
  supportsDetachedResume = true,
  hook: (state?: Record<string, unknown>) => void = () => {},
  outcome: number = ACTIVATION_ACTIVATED,
): void {
  class DefinedElement {}
  if (supportsDetachedResume) {
    (DefinedElement.prototype as unknown as { [ACTIVATE]?: (state?: Record<string, unknown>) => number })[ACTIVATE] =
      (state) => {
        hook(state);
        return outcome;
      };
  }
  definedTags.set(tag, DefinedElement);
  const resolve = whenDefinedResolvers.get(tag);
  if (resolve) resolve();
}

/** Fire the fake document's `DOMContentLoaded`, honoring `{ once: true }`. */
function fireDomContentLoaded(): void {
  const list = documentListeners.get('DOMContentLoaded') ?? [];
  const survivors: Array<{ handler: () => void; once: boolean }> = [];
  for (const entry of list) {
    entry.handler();
    if (!entry.once) survivors.push(entry);
  }
  documentListeners.set('DOMContentLoaded', survivors);
}

function setDocumentReadyState(readyState: 'loading' | 'interactive' | 'complete'): void {
  (document as unknown as { readyState: string }).readyState = readyState;
}

async function flush(): Promise<void> {
  await new Promise<void>((r) => queueMicrotask(r));
  await new Promise<void>((r) => queueMicrotask(r));
}

/** Drain macrotask turns, which a time-sliced drain yields across. */
async function settle(turns = 12): Promise<void> {
  for (let i = 0; i < turns; i++) {
    await new Promise<void>((r) => setTimeout(r, 0));
  }
}

function boundaryEvents(): Array<{ type: string; detail?: unknown }> {
  return dispatchedEvents.filter((e) => e.type === 'webui:boundary-hydrated');
}

installGlobals();

const {
  __resetStreamingCoordinatorForTests,
  __enqueueSentinelForTests,
  __isHaltedForTests,
  __pendingTagWaiterCountForTests,
  __pendingUndefinedRootCountForTests,
  __elementHasPendingStateForTests,
  __installTruncationGuardForTests,
  __streamingRetentionStateForTests,
} = await import('./streaming.js');

const {
  configureDpuFallback,
  openSpanCountForTests: __openSpanCountForTests,
  pendingBarrierRootCountForTests: __pendingBarrierRootCountForTests,
} = await import('./streaming-coordinator.js');

const { streamingHooks } = await import('./streaming-hooks.js');
const styleCatalogContract = await import('./element/style-catalog-contract.js');

/**
 * The shared activation-outcome contract (`streaming-mode.ts`).
 *
 * Fake hooks below return these instead of bare numbers so a renumbering
 * cannot leave the tests asserting a code the coordinator no longer speaks.
 */
const {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_MISSING_TEMPLATE,
  ACTIVATION_STATIC_HOST_OPT_OUT,
} = await import('./streaming-mode.js');

const {
  beginStreamingGate,
  __resetLifecycleForTests,
  __getLifecycleStateForTests,
} = await import('./lifecycle.js');

/** Drive a fake sentinel through the coordinator's real pump. */
function enqueue(sentinel: FakeElement): void {
  __enqueueSentinelForTests(sentinel as unknown as Element);
}

/** Introspect stashed pending-boundary state on a fake element. */
function hasPending(el: FakeElement): boolean {
  return __elementHasPendingStateForTests(el as unknown as Element);
}

/** Whether a fake element still advertises itself as a streamed SSR host. */
function hasWs(el: FakeElement): boolean {
  return el.hasAttribute('data-ws');
}

function hasStreamingAttrs(el: FakeElement): boolean {
  return hasWs(el) ||
    el.hasAttribute('data-ws-span') ||
    el.hasAttribute('data-ws-enclosing');
}

/** The live `window.__webui` object the coordinator writes its handoff into. */
function webuiGlobal(): Record<string, unknown> {
  return (globalThis as unknown as { window: { __webui: Record<string, unknown> } }).window.__webui;
}

/** Mark tags as already-defined so their roots activate synchronously. */
function predefine(...tags: string[]): void {
  for (const tag of tags) definedTags.set(tag, class {});
}

/**
 * Collect the coordinator's fatal-failure log instead of silencing it.
 *
 * A halt is only correct if it names the right defect, so these tests assert on
 * the reason text rather than on the halt flag alone.
 */
function captureErrors(): {
  readonly messages: string[];
  restore(): void;
} {
  const messages: string[] = [];
  const previous = console.error;
  console.error = (...args: unknown[]): void => {
    messages.push(args.map((arg) => String(arg)).join(' '));
  };
  return {
    messages,
    restore(): void {
      console.error = previous;
    },
  };
}

function assertLogged(messages: readonly string[], fragment: string): void {
  assert.ok(
    messages.some((message) => message.includes(fragment)),
    `expected a failure mentioning "${fragment}", got: ${
      messages.join(' | ') || '(nothing logged)'
    }`,
  );
}

/** Patches queued for late activation accumulate in a null-prototype object
 *  (network-supplied keys must never reach `Object.prototype`), so copy them
 *  into plain objects before strict deep-equality assertions. Keys are defined
 *  rather than assigned so a `__proto__` key stays an own data property instead
 *  of silently retargeting the copy's prototype and hiding a pollution bug. */
function plainPatches(
  patches: Array<Record<string, unknown>>,
): Array<Record<string, unknown>> {
  return patches.map((patch) => {
    const plain: Record<string, unknown> = {};
    for (const key of Object.keys(patch)) {
      Object.defineProperty(plain, key, {
        value: patch[key],
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    return plain;
  });
}

// ── Boundary DOM builders ────────────────────────────────────────────

interface BuiltBoundary {
  root: FakeNode;
  sentinel: FakeElement;
  scriptEl: FakeElement;
  startMarker: (FakeNode & { data: string }) | null;
  endMarker: (FakeNode & { data: string }) | null;
  roots: FakeElement[];
}

/** Mirror the server's root marker for fake WebUI components. A custom element
 * without the branded activation hook remains unmarked, modeling unrelated
 * third-party custom elements inside a boundary. */
function markStreamedRoots(nodes: FakeNode[]): void {
  const pending = [...nodes];
  while (pending.length !== 0) {
    const node = pending.pop() as FakeNode & { _children?: FakeNode[] };
    if (node.nodeType === 1) {
      const el = node as FakeElement;
      if (typeof el[ACTIVATE] === 'function') el.setAttribute('data-ws', '');
      let shadowChild = el.shadowRoot?.firstChild ?? null;
      while (shadowChild) {
        pending.push(shadowChild);
        shadowChild = shadowChild.nextSibling;
      }
    }
    if (node._children) {
      for (let i = 0; i < node._children.length; i++) pending.push(node._children[i]);
    }
  }
}

function currentCheckpointPayload(bootstrap: object): object {
  if (bootstrap === null) return bootstrap;
  return {
    componentStyles: {
      version: 1,
      strategy: 'style',
      resources: {},
      closures: {},
    },
    ...bootstrap,
  };
}

/** Build a boundary with a marker pair wrapping `roots`. */
function buildBoundary(sequence: number, terminal: number, roots: FakeElement[], bootstrap: object): BuiltBoundary {
  markStreamedRoots(roots);
  const start = comment(`wb:${sequence}`);
  const end = comment(`/wb:${sequence}`);
  const scriptEl = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      sequence,
      terminal === 1 ? 4 : 0,
      terminal === 1 ? 0 : sequence,
      terminal === 1
        ? bootstrap
        : currentCheckpointPayload({ declarationId: sequence, ...bootstrap }),
    ]),
  });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [start, ...roots, end, scriptEl, sentinel]);
  return { root, sentinel, scriptEl, startMarker: start, endMarker: end, roots };
}

/** Build a markerless boundary (no new roots — tail/terminal resync). */
function buildMarkerless(sequence: number, terminal: number, bootstrap: object): BuiltBoundary {
  const scriptEl = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      sequence,
      terminal === 1 ? 4 : 0,
      0,
      terminal === 1
        ? bootstrap
        : currentCheckpointPayload({ declarationId: 0, ...bootstrap }),
    ]),
  });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [scriptEl, sentinel]);
  return { root, sentinel, scriptEl, startMarker: null, endMarker: null, roots: [] };
}

function buildUpdatableBoundary(
  recordSequence: number,
  boundaryId: number,
  roots: FakeElement[],
  bootstrap: object,
): BuiltBoundary {
  markStreamedRoots(roots);
  const start = comment(`wb:${boundaryId}`);
  const end = comment(`/wb:${boundaryId}`);
  const scriptEl = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      recordSequence,
      1,
      boundaryId,
      currentCheckpointPayload({ declarationId: boundaryId, ...bootstrap }),
    ]),
  });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [start, ...roots, end, scriptEl, sentinel]);
  return { root, sentinel, scriptEl, startMarker: start, endMarker: end, roots };
}

function buildStateUpdate(
  recordSequence: number,
  boundaryId: number,
  patch: Record<string, unknown>,
): BuiltBoundary {
  const scriptEl = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([recordSequence, 2, boundaryId, patch]),
  });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [scriptEl, sentinel]);
  return { root, sentinel, scriptEl, startMarker: null, endMarker: null, roots: [] };
}

/** Build a generated component span completion with no prior checkpoint. */
function buildSpanCompletion(
  recordSequence: number,
  spanId: number,
  host: FakeElement,
  bootstrap: object,
): BuiltBoundary {
  host.setAttribute('data-ws', '');
  host.setAttribute('data-ws-span', String(spanId));
  const start = comment(`ws:${spanId}`);
  const end = comment(`/ws:${spanId}`);
  const scriptEl = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      recordSequence,
      3,
      spanId,
      currentCheckpointPayload(bootstrap),
    ]),
  });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [start, host, end, scriptEl, sentinel]);
  return {
    root,
    sentinel,
    scriptEl,
    startMarker: start,
    endMarker: end,
    roots: [host],
  };
}

/** Build a boundary whose payload script carries arbitrary (possibly
 *  malformed) text, while keeping a real marker pair around `roots`. Used to
 *  prove that a rejected boundary's scaffolding is still fully cleaned. */
function buildRawBoundary(sequence: number, rawText: string, roots: FakeElement[]): BuiltBoundary {
  markStreamedRoots(roots);
  const start = comment(`wb:${sequence}`);
  const end = comment(`/wb:${sequence}`);
  const scriptEl = element('script', { attrs: { 'data-webui-boundary': '' }, text: rawText });
  const sentinel = element('webui-hydrate');
  const root = body();
  link(root, [start, ...roots, end, scriptEl, sentinel]);
  return { root, sentinel, scriptEl, startMarker: start, endMarker: end, roots };
}

interface BuiltSpanScenario {
  root: FakeNode;
  boundaryStart: FakeNode & { data: string };
  boundaryEnd: FakeNode & { data: string };
  boundaryScript: FakeElement;
  boundarySentinel: FakeElement;
  spanStart: FakeNode & { data: string };
  spanEnd: FakeNode & { data: string };
  spanScript: FakeElement;
  spanSentinel: FakeElement;
  parent: FakeElement;
  child: FakeElement;
}

/** Build one early boundary inside an unfinished component host. */
function buildSpanScenario(
  parent: FakeElement,
  child: FakeElement,
  options: {
    updatable?: boolean;
    spanId?: number;
    enclosingMarker?: number;
    boundarySequence?: number;
    spanSequence?: number;
    nestedLight?: boolean;
    includeCompletion?: boolean;
  } = {},
): BuiltSpanScenario {
  const spanId = options.spanId ?? 0;
  const boundarySequence = options.boundarySequence ?? 0;
  const spanSequence = options.spanSequence ?? boundarySequence + 1;
  parent.setAttribute('data-ws', '');
  parent.setAttribute('data-ws-span', String(spanId));
  child.setAttribute('data-ws', '');
  child.setAttribute(
    'data-ws-enclosing',
    String(options.enclosingMarker ?? spanId),
  );

  const boundaryStart = comment('wb:0');
  const boundaryEnd = comment('/wb:0');
  const boundaryScript = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      boundarySequence,
      options.updatable ? 1 : 0,
      0,
      currentCheckpointPayload({
        declarationId: 9,
        enclosingSpanInstanceId: spanId,
        state: { scope: 'child' },
      }),
    ]),
  });
  const boundarySentinel = element('webui-hydrate');
  const boundaryNodes: FakeNode[] = [
    boundaryStart,
    child,
    boundaryEnd,
    boundaryScript,
    boundarySentinel,
  ];

  if (parent.shadowRoot) {
    link(parent.shadowRoot, boundaryNodes);
  } else if (options.nestedLight) {
    const wrapper = element('section');
    link(wrapper, boundaryNodes);
    link(parent, [wrapper]);
  } else {
    link(parent, boundaryNodes);
  }

  const spanStart = comment(`ws:${spanId}`);
  const spanEnd = comment(`/ws:${spanId}`);
  const spanScript = element('script', {
    attrs: { 'data-webui-boundary': '' },
    text: JSON.stringify([
      spanSequence,
      3,
      spanId,
      currentCheckpointPayload({ state: { scope: 'parent' } }),
    ]),
  });
  const spanSentinel = element('webui-hydrate');
  const root = body();
  link(
    root,
    options.includeCompletion === false
      ? [spanStart, parent]
      : [spanStart, parent, spanEnd, spanScript, spanSentinel],
  );
  return {
    root,
    boundaryStart,
    boundaryEnd,
    boundaryScript,
    boundarySentinel,
    spanStart,
    spanEnd,
    spanScript,
    spanSentinel,
    parent,
    child,
  };
}

/** Assert a boundary left no discoverable scaffolding (sentinel, payload
 *  script, and marker pair all detached) while every SSR root remains in the
 *  tree — the invariant every reject path must uphold. */
function assertScaffoldCleaned(b: BuiltBoundary): void {
  assert.equal(b.sentinel.parentNode, null, 'sentinel removed');
  assert.equal(b.scriptEl.parentNode, null, 'payload script removed');
  assert.equal(b.startMarker?.parentNode ?? null, null, 'start marker removed');
  assert.equal(b.endMarker?.parentNode ?? null, null, 'end marker removed');
  for (const r of b.roots) {
    assert.equal(r.parentNode, b.root, 'SSR root retained');
  }
}

describe('streaming inline styles', () => {
  for (const exhausted of [false, true]) {
    test(`reports ${exhausted ? 'the inline stylesheet scan budget' : 'the unresolved inline stylesheet IDs'}`, async () => {
      __resetStreamingCoordinatorForTests();
      const { messages, restore } = captureErrors();
      try {
        // A single sibling lets range discovery succeed even when the
        // subsequent walk through its descendants runs out of budget.
        const children = exhausted
          ? Array.from({ length: MAX_MARKER_SCAN_NODES }, () => element('span'))
          : [];
        const boundary = buildBoundary(0, 0, [element('div', { children })], {
          styleInventory: '03',
          componentStyles: {
            version: 1,
            strategy: 'style',
            resources: {
              'first-card': { kind: 'style', css: null },
              'second-card': { kind: 'style', css: null },
            },
            closures: {},
          },
        });
        enqueue(boundary.sentinel);
        await flush();
        assertLogged(messages, exhausted
          ? `Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes`
          : 'Missing inline component stylesheet in streaming checkpoint: first-card, second-card');
        assert.equal(webuiGlobal().styleInventory, undefined);
        assertScaffoldCleaned(boundary);
      } finally {
        restore();
      }
    });
  }

  test('resolves an early inline style in forward DFS order before exceeding the 50k node budget', async () => {
    __resetStreamingCoordinatorForTests();
    const { messages, restore } = captureErrors();
    try {
      const styleEl = element('style', {
        attrs: {
          'data-webui-resource': 'early-card',
          'data-webui-strategy': 'style',
          'data-ws-style': '',
        },
        text: ':host{display:block}',
      });
      const trailing = Array.from({ length: MAX_MARKER_SCAN_NODES + 5 }, () => element('span'));
      const boundary = buildBoundary(0, 0, [element('div', { children: [styleEl, ...trailing] })], {
        styleInventory: '01',
        componentStyles: {
          version: 1,
          strategy: 'style',
          resources: {
            'early-card': { kind: 'style', css: null },
          },
          closures: { 'early-card': ['early-card'] },
        },
      });
      enqueue(boundary.sentinel);
      await flush();
      assert.equal(
        messages.some(m => m.includes('Inline component stylesheet scan exceeded')),
        false,
        `forward DFS should resolve early-card before scanning trailing siblings: ${messages.join('; ')}`,
      );
      assert.equal(styleEl.getAttribute('data-ws-style'), null, 'resolved source marker should be stripped');
      assertScaffoldCleaned(boundary);
    } finally {
      restore();
    }
  });

  test('resolves a streamed .style.css override inside a link-default checkpoint', async () => {
    __resetStreamingCoordinatorForTests();
    const { messages, restore } = captureErrors();
    try {
      const styleEl = element('style', {
        attrs: {
          'data-webui-resource': 'inline-override',
          'data-webui-strategy': 'style',
          'data-ws-style': '',
        },
        text: 'inline-override { color: green; }',
      });
      const boundary = buildBoundary(0, 0, [element('div', { children: [styleEl] })], {
        styleInventory: '01',
        componentStyles: {
          version: 1,
          strategy: 'link',
          resources: {
            'link-card': { kind: 'link', href: '/link-card.css' },
            'inline-override': { kind: 'style', css: null },
          },
          closures: { 'link-card': ['link-card', 'inline-override'] },
        },
      });
      enqueue(boundary.sentinel);
      await flush();
      assert.deepEqual(messages, []);
      assert.equal(styleEl.getAttribute('data-ws-style'), null);
      assertScaffoldCleaned(boundary);
    } finally {
      restore();
    }
  });
});

// ── Tests ────────────────────────────────────────────────────────────

describe('streaming coordinator pipeline', () => {
  beforeEach(() => {
    installGlobals();
    elementRegistry = [];
    // Reset coordinator first (it abandons any waiters, settling their
    // late-activation counts), then zero the shared lifecycle, then reopen
    // the streaming gate so completion is boundary/late-activation-driven.
    __resetStreamingCoordinatorForTests();
    __resetLifecycleForTests();
    beginStreamingGate();
  });

  test('commits a boundary: activates its root and removes all scaffolding', async () => {
    const activated: string[] = [];
    const counter = element('my-counter', { hook() { activated.push('my-counter'); } });
    const b = buildBoundary(0, 0, [counter], { state: { n: 1 } });

    predefine('my-counter');
    enqueue(b.sentinel);
    await flush();

    assert.deepEqual(activated, ['my-counter']);
    assert.equal(__isHaltedForTests(), false);
    // Scaffolding gone; the activated root itself stays in the tree.
    assert.equal(b.sentinel.parentNode, null, 'sentinel removed');
    assert.equal(b.scriptEl.parentNode, null, 'payload script removed');
    assert.equal(b.startMarker?.parentNode, null, 'start marker removed');
    assert.equal(b.endMarker?.parentNode, null, 'end marker removed');
    assert.equal(counter.parentNode, b.root, 'activated root retained');
    assert.equal(documentWalkCalls, 0, 'valid streams never scan the document');
  });

  test('orders runtime boundary occurrences independently of repeated declaration IDs', async () => {
    const activated: string[] = [];
    const firstRoot = element('repeated-boundary-root', {
      hook() {
        activated.push('first');
      },
    });
    const secondRoot = element('repeated-boundary-root', {
      hook() {
        activated.push('second');
      },
    });
    predefine('repeated-boundary-root');

    enqueue(buildBoundary(
      0,
      0,
      [firstRoot],
      { declarationId: 17 },
    ).sentinel);
    await flush();
    enqueue(buildBoundary(
      1,
      0,
      [secondRoot],
      { declarationId: 17 },
    ).sentinel);
    await flush();

    assert.deepEqual(activated, ['first', 'second']);
    assert.equal(__isHaltedForTests(), false);
  });

  test('commits boundaries out of order with stateRef deltas and rejects duplicates or out-of-range IDs', async () => {
    const buildTargetBoundary = (
      sequence: number,
      target: number,
      roots: FakeElement[],
      bootstrap: object,
    ): BuiltBoundary => {
      markStreamedRoots(roots);
      const start = comment(`wb:${target}`);
      const end = comment(`/wb:${target}`);
      const scriptEl = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          sequence,
          0,
          target,
          currentCheckpointPayload({ declarationId: target, ...bootstrap }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      const root = body();
      link(root, [start, ...roots, end, scriptEl, sentinel]);
      return { root, sentinel, scriptEl, startMarker: start, endMarker: end, roots };
    };

    const activated: Array<{ id: string; state: Record<string, unknown> | undefined }> = [];
    const root1 = element('ooo-boundary-root', {
      hook(state) {
        activated.push({ id: 'b1', state });
      },
    });
    const root0 = element('ooo-boundary-root', {
      hook(state) {
        activated.push({ id: 'b0', state });
      },
    });
    predefine('ooo-boundary-root');

    // Boundary 1 arrives FIRST (sequence 0), then boundary 0 arrives SECOND (sequence 1) with stateRef: 0.
    const b1 = buildUpdatableBoundary(0, 1, [root1], {
      declarationId: 1,
      state: { shared: 'yes', one: 1 },
    });
    const b0 = buildTargetBoundary(1, 0, [root0], {
      declarationId: 0,
      stateRef: 0,
      stateDelta: { zero: 0 },
    });
    enqueue(b1.sentinel);
    enqueue(b0.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), false);
    assert.deepEqual(activated, [
      { id: 'b1', state: { shared: 'yes', one: 1 } },
      { id: 'b0', state: { shared: 'yes', one: 1, zero: 0 } },
    ]);

    // Duplicate boundary ID (target 1 again at sequence 2) must fail closed.
    const previousError = console.error;
    console.error = () => {};
    try {
      const dupRoot = element('ooo-boundary-root', { hook() {} });
      const dup = buildTargetBoundary(2, 1, [dupRoot], { declarationId: 1 });
      enqueue(dup.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assertScaffoldCleaned(dup);
      assert.equal(hasStreamingAttrs(dupRoot), false);
    } finally {
      console.error = previousError;
    }
  });

  test('rejects out-of-range runtime BoundaryInstanceId', async () => {
    const previousError = console.error;
    console.error = () => {};
    try {
      const root = element('oor-boundary-root', { hook() {} });
      predefine('oor-boundary-root');
      const boundary = buildUpdatableBoundary(0, 512, [root], { declarationId: 4 });

      enqueue(boundary.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assertScaffoldCleaned(boundary);
      assert.equal(hasStreamingAttrs(root), false);
    } finally {
      console.error = previousError;
    }
  });

  test('applies state updates without reactivating an updatable boundary', async () => {
    const activations: Array<Record<string, unknown> | undefined> = [];
    const updates: Array<Record<string, unknown>> = [];
    const weather = element('weather-panel', {
      hook(state) {
        activations.push(state);
      },
      setState(state) {
        updates.push(state);
      },
    });
    predefine('weather-panel');

    const checkpoint = buildUpdatableBoundary(
      0,
      0,
      [weather],
      { state: { status: 'loading' } },
    );
    enqueue(checkpoint.sentinel);
    await flush();
    assert.deepEqual(__streamingRetentionStateForTests(), [1, 1]);
    const update = buildStateUpdate(1, 0, {
      status: 'ready',
      forecast: 'Sunny',
    });
    enqueue(update.sentinel);
    await flush();
    const terminal = buildMarkerless(2, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    assert.deepEqual(activations, [{ status: 'loading' }]);
    assert.deepEqual(updates, [{ status: 'ready', forecast: 'Sunny' }]);
    assertScaffoldCleaned(checkpoint);
    assert.equal(update.sentinel.parentNode, null);
    assert.equal(update.scriptEl.parentNode, null);
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
    assert.deepEqual(
      __streamingRetentionStateForTests(),
      [0, 0],
      'terminal releases retained boundary roots',
    );
  });

  test('a throwing setState degrades one root without halting the stream', async () => {
    const previousError = console.error;
    const errors: string[] = [];
    console.error = (message?: unknown) => {
      errors.push(String(message));
    };
    try {
      const updates: Array<Record<string, unknown>> = [];
      const activations: Array<Record<string, unknown> | undefined> = [];
      // An application component whose own change handler throws.
      const weather = element('weather-panel', {
        hook() {},
        setState() {
          throw new Error('boom');
        },
      });
      // A healthy sibling inside the same boundary.
      const stats = element('stat-panel', {
        hook() {},
        setState(state) {
          updates.push(state);
        },
      });
      const late = element('late-panel', {
        hook(state) {
          activations.push(state);
        },
      });
      predefine('weather-panel', 'stat-panel', 'late-panel');

      const checkpoint = buildUpdatableBoundary(
        0,
        0,
        [weather, stats],
        { state: { status: 'loading' } },
      );
      enqueue(checkpoint.sentinel);
      await flush();

      enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
      await flush();

      // A later boundary must still hydrate.
      const second = buildUpdatableBoundary(2, 1, [late], { state: { n: 1 } });
      enqueue(second.sentinel);
      await flush();
      assert.equal(
        __isHaltedForTests(),
        false,
        `stream halted after the failing update; errors=${errors.join('|')}`,
      );

      const terminal = buildMarkerless(3, 1, {});
      enqueue(terminal.sentinel);
      await flush();

      assert.equal(
        errors.some((message) =>
          message.includes('state update failed for <weather-panel>')
        ),
        true,
        'the failing root is reported',
      );
      assert.deepEqual(
        updates,
        [{ status: 'ready' }],
        'a healthy sibling in the same boundary still receives the patch',
      );
      assert.deepEqual(
        activations,
        [{ n: 1 }],
        'a later boundary still hydrates',
      );
      assert.equal(__isHaltedForTests(), false);
      assert.equal(__getLifecycleStateForTests().completed, true);
      assert.deepEqual(
        __streamingRetentionStateForTests(),
        [0, 0],
        'terminal still releases retained boundary roots',
      );
    } finally {
      console.error = previousError;
    }
  });

  test('replays updates that arrive before an island definition after activation', async () => {
    const activations: Array<Record<string, unknown> | undefined> = [];
    const updates: Array<Record<string, unknown>> = [];
    const weather = element('weather-panel', {
      hook(state) {
        activations.push(state);
      },
      setState(state) {
        updates.push(state);
      },
    });

    const checkpoint = buildUpdatableBoundary(
      0,
      0,
      [weather],
      { state: { status: 'loading', location: 'Seattle' } },
    );
    enqueue(checkpoint.sentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    enqueue(buildStateUpdate(2, 0, { forecast: 'Rain' }).sentinel);
    await flush();

    assert.deepEqual(activations, []);
    assert.deepEqual(updates, []);
    assert.equal(hasPending(weather), true);

    defineTag('weather-panel');
    await flush();
    assert.deepEqual(activations, [{
      status: 'loading',
      location: 'Seattle',
    }]);
    assert.deepEqual(
      plainPatches(updates),
      [{
        status: 'ready',
        forecast: 'Rain',
      }],
    );

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('terminal cleanup preserves a queued update until late hydration', async () => {
    const activations: Array<Record<string, unknown> | undefined> = [];
    const updates: Array<Record<string, unknown>> = [];
    const late = element('terminal-late-panel', {
      hook(state) {
        activations.push(state);
      },
      setState(state) {
        updates.push(state);
      },
    });

    enqueue(buildUpdatableBoundary(
      0,
      0,
      [late],
      { state: { status: 'loading' } },
    ).sentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'stale' }).sentinel);
    await flush();
    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();

    assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
    defineTag('terminal-late-panel');
    await flush();

    assert.deepEqual(activations, [{ status: 'loading' }]);
    assert.deepEqual(
      plainPatches(updates),
      [{ status: 'stale' }],
      'the last committed update replays exactly once after terminal',
    );
    assert.equal(hasPending(late), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('a root whose activation fails never receives later updates', async () => {
    const previousError = console.error;
    const errors: string[] = [];
    console.error = (message?: unknown) => {
      errors.push(String(message));
    };
    try {
      const brokenUpdates: Array<Record<string, unknown>> = [];
      const healthyUpdates: Array<Record<string, unknown>> = [];
      const broken = element('broken-panel', {
        hook() {
          throw new Error('activation exploded');
        },
        setState(state) {
          brokenUpdates.push(state);
        },
      });
      const healthy = element('healthy-panel', {
        hook() {},
        setState(state) {
          healthyUpdates.push(state);
        },
      });

      enqueue(buildUpdatableBoundary(
        0,
        0,
        [broken, healthy],
        { state: { status: 'loading' } },
      ).sentinel);
      await flush();

      defineTag('broken-panel');
      defineTag('healthy-panel');
      await flush();

      assert.equal(
        errors.some((message) =>
          message.includes('late activation failed for <broken-panel>')
        ),
        true,
        'the failing activation is reported',
      );

      enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
      await flush();

      // `data-ws` is stripped on the throwing path too, so inferring liveness
      // from its absence would deliver this update to an inert root forever.
      assert.deepEqual(
        brokenUpdates,
        [],
        'a root that never activated is not an update target',
      );
      assert.deepEqual(
        plainPatches(healthyUpdates),
        [{ status: 'ready' }],
        'its healthy sibling still receives the patch',
      );
      assert.equal(__isHaltedForTests(), false);

      enqueue(buildMarkerless(2, 1, {}).sentinel);
      await flush();
      assert.equal(__getLifecycleStateForTests().completed, true);
      assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
    } finally {
      console.error = previousError;
    }
  });

  test('one boundary mixing live and deferred roots updates both exactly once', async () => {
    const liveUpdates: Array<Record<string, unknown>> = [];
    const lateUpdates: Array<Record<string, unknown>> = [];
    const live = element('live-panel', {
      hook() {},
      setState(state) {
        liveUpdates.push(state);
      },
    });
    const late = element('late-panel', {
      hook() {},
      setState(state) {
        lateUpdates.push(state);
      },
    });
    predefine('live-panel');

    enqueue(buildUpdatableBoundary(
      0,
      0,
      [live, late],
      { state: { status: 'loading' } },
    ).sentinel);
    await flush();

    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    assert.deepEqual(
      plainPatches(liveUpdates),
      [{ status: 'ready' }],
      'the already-defined root updates immediately',
    );
    assert.deepEqual(lateUpdates, [], 'the deferred root waits');

    defineTag('late-panel');
    await flush();
    assert.deepEqual(
      plainPatches(lateUpdates),
      [{ status: 'ready' }],
      'the deferred root replays the queued patch exactly once on activation',
    );
    assert.deepEqual(
      plainPatches(liveUpdates),
      [{ status: 'ready' }],
      'activating a sibling does not re-deliver the patch to a live root',
    );

    enqueue(buildStateUpdate(2, 0, { forecast: 'Sunny' }).sentinel);
    await flush();
    assert.deepEqual(
      plainPatches(liveUpdates),
      [{ status: 'ready' }, { forecast: 'Sunny' }],
    );
    assert.deepEqual(
      plainPatches(lateUpdates),
      [{ status: 'ready' }, { forecast: 'Sunny' }],
      'both roots converge on the same final state',
    );

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
  });

  test('updates nested roots retained behind an undefined outer island', async () => {
    const outerActivations: Array<Record<string, unknown> | undefined> = [];
    const innerActivations: Array<Record<string, unknown> | undefined> = [];
    const outerUpdates: Array<Record<string, unknown>> = [];
    const innerUpdates: Array<Record<string, unknown>> = [];
    const inner = element('inner-panel', {
      hook(state) {
        innerActivations.push(state);
      },
      setState(state) {
        innerUpdates.push(state);
      },
    });
    const outer = element('outer-panel', {
      children: [inner],
      hook(state) {
        outerActivations.push(state);
      },
      setState(state) {
        outerUpdates.push(state);
      },
    });
    predefine('inner-panel');

    enqueue(buildUpdatableBoundary(
      0,
      0,
      [outer],
      { state: { status: 'loading' } },
    ).sentinel);
    await flush();
    assert.deepEqual(
      __streamingRetentionStateForTests(),
      [1, 2],
      'the outer barrier does not hide nested roots from bounded retention',
    );

    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    defineTag('outer-panel');
    await flush();

    assert.deepEqual(outerActivations, [{ status: 'loading' }]);
    assert.deepEqual(innerActivations, [{ status: 'loading' }]);
    assert.deepEqual(
      __streamingRetentionStateForTests(),
      [1, 2],
      'definition preserves the complete retained update set',
    );

    enqueue(buildStateUpdate(2, 0, { forecast: 'Sunny' }).sentinel);
    await flush();
    assert.deepEqual(
      plainPatches(outerUpdates),
      [{ status: 'ready' }, { forecast: 'Sunny' }],
    );
    assert.deepEqual(
      plainPatches(innerUpdates),
      [{ status: 'ready' }, { forecast: 'Sunny' }],
    );

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
  });

  test('a queued patch that throws degrades one root without stranding its retained descendants', async () => {
    const previousError = console.error;
    const errors: string[] = [];
    console.error = (message?: unknown) => {
      errors.push(String(message));
    };
    try {
      const innerActivations: Array<Record<string, unknown> | undefined> = [];
      const innerUpdates: Array<Record<string, unknown>> = [];
      const inner = element('inner-panel', {
        hook(state) {
          innerActivations.push(state);
        },
        setState(state) {
          innerUpdates.push(state);
        },
      });
      // The late-defining outer island's own change handler throws while
      // replaying the patch queued during its deferral.
      const outer = element('outer-panel', {
        children: [inner],
        hook() {},
        setState() {
          throw new Error('boom');
        },
      });
      predefine('inner-panel');

      enqueue(buildUpdatableBoundary(
        0,
        0,
        [outer],
        { state: { status: 'loading' } },
      ).sentinel);
      await flush();
      enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
      await flush();

      defineTag('outer-panel');
      await flush();

      assert.equal(
        errors.some((message) =>
          message.includes('state update failed for <outer-panel>')
        ),
        true,
        'the throwing root is reported as a state-update failure',
      );
      assert.deepEqual(
        innerActivations,
        [{ status: 'loading' }],
        'the retained descendant still activates behind the failed patch',
      );
      assert.deepEqual(
        plainPatches(innerUpdates),
        [{ status: 'ready' }],
        'the retained descendant still receives the queued patch',
      );
      assert.equal(hasWs(inner), false);
      assert.equal(__isHaltedForTests(), false);

      enqueue(buildMarkerless(2, 1, {}).sentinel);
      await flush();
      assert.equal(__getLifecycleStateForTests().completed, true);
    } finally {
      console.error = previousError;
    }
  });

  test('a dormant compiler-owned host still receives its queued patch', async () => {
    const updates: Array<Record<string, unknown>> = [];
    // A static host opts out of boundary-commit activation but must stay a
    // valid update target: an explicit state write is exactly what wakes it,
    // and the immediate commit path already writes to it.
    const staticHost = element('static-panel', {
      hook() {},
      activationOutcome: ACTIVATION_STATIC_HOST_OPT_OUT,
      setState(state) {
        updates.push(state);
      },
    });

    enqueue(buildUpdatableBoundary(
      0,
      0,
      [staticHost],
      { state: { status: 'loading' } },
    ).sentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    assert.deepEqual(updates, [], 'the patch waits while the tag is undefined');

    defineTag('static-panel');
    await flush();
    assert.deepEqual(plainPatches(updates), [{ status: 'ready' }]);

    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('rejects state updates for final boundaries', async () => {
    const previousError = console.error;
    console.error = () => {};
    try {
      const root = element('my-final', { hook() {}, setState() {} });
      predefine('my-final');
      enqueue(buildBoundary(0, 0, [root], { state: {} }).sentinel);
      await flush();
      const update = buildStateUpdate(1, 0, { value: 1 });
      enqueue(update.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assert.equal(update.sentinel.parentNode, null);
      assert.equal(update.scriptEl.parentNode, null);
    } finally {
      console.error = previousError;
    }
  });

  test('halts when updatable-boundary retention exceeds its fixed limit', async () => {
    const previousError = console.error;
    console.error = () => {};
    try {
      for (let boundary = 0; boundary <= 128; boundary++) {
        enqueue(buildUpdatableBoundary(boundary, boundary, [], {}).sentinel);
      }
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assert.deepEqual(
        __streamingRetentionStateForTests(),
        [0, 0],
        'failure releases every retained response reference',
      );
    } finally {
      console.error = previousError;
    }
  });

  test('merges styleInventory, staticHosts, css, and style checkpoint deltas cumulatively', async () => {
    const first = buildBoundary(0, 0, [], {
      styleInventory: '0100',
      staticHosts: ['host-a'],
      css: ['a.css'],
      styles: ['my-a'],
    });
    enqueue(first.sentinel);
    await flush();

    const second = buildBoundary(1, 0, [], {
      styleInventory: '0002',
      staticHosts: ['host-b'],
      css: ['b.css'],
      styles: ['my-b'],
    });
    enqueue(second.sentinel);
    await flush();

    assert.equal(webuiGlobal().styleInventory, '0102');
    assert.deepEqual(webuiGlobal().staticHosts, ['host-a', 'host-b']);
    assert.deepEqual(webuiGlobal().css, ['a.css', 'b.css']);
    assert.deepEqual(webuiGlobal().styles, ['my-a', 'my-b']);

    const repeated = buildBoundary(2, 0, [], {
      styleInventory: '01',
      staticHosts: ['host-a'],
      css: ['a.css'],
      styles: ['my-a'],
    });
    enqueue(repeated.sentinel);
    await flush();
    assert.equal(webuiGlobal().styleInventory, '0102', 'a shorter repeated style delta preserves bits');
    assert.deepEqual(webuiGlobal().staticHosts, ['host-a', 'host-b'], 'a repeated staticHosts delta is deduplicated');
    assert.deepEqual(webuiGlobal().css, ['a.css', 'b.css'], 'a repeated CSS delta is deduplicated');
    assert.deepEqual(webuiGlobal().styles, ['my-a', 'my-b'], 'a repeated style delta is deduplicated');

    const empty = buildMarkerless(3, 1, {});
    enqueue(empty.sentinel);
    await flush();
    assert.equal(webuiGlobal().styleInventory, '0102');
    assert.deepEqual(webuiGlobal().staticHosts, ['host-a', 'host-b']);
  });

  test('ORs styleInventory bytes by position when checkpoint lengths differ', async () => {
    const first = buildBoundary(0, 0, [], { styleInventory: '01' });
    const second = buildBoundary(1, 0, [], { styleInventory: '0002' });
    enqueue(first.sentinel);
    await flush();
    enqueue(second.sentinel);
    await flush();

    assert.equal(webuiGlobal().styleInventory, '0102', 'short styleInventory strings are padded on the right');
  });

  test('accepts uppercase and lowercase ASCII styleInventory hex', async () => {
    const boundary = buildBoundary(0, 0, [], { styleInventory: '0123456789abcdefABCDEF' });
    enqueue(boundary.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), false);
    assert.equal(webuiGlobal().styleInventory, '0123456789abcdefabcdef');
  });

  test('halts the stream when a checkpoint omits componentStyles', async () => {
    const previousError = console.error;
    console.error = () => {};
    try {
      const boundary = buildRawBoundary(0, '[0,0,0,{"state":{}}]', []);
      enqueue(boundary.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assert.equal(__getLifecycleStateForTests().completed, false);
    } finally {
      console.error = previousError;
    }
  });

  test('halts the stream when a checkpoint payload is not an object', async () => {
    // The envelope parser no longer re-validates fields written by our own
    // serializer, so a structurally impossible payload is caught by the commit
    // path's error boundary instead. The stream must still fail closed.
    const previousError = console.error;
    console.error = () => {};
    try {
      const boundary = buildRawBoundary(
        0,
        JSON.stringify([0, 0, 0, null]),
        [],
      );
      enqueue(boundary.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assert.equal(__getLifecycleStateForTests().completed, false);
    } finally {
      console.error = previousError;
    }
  });

  test('halts and cleans the range when a state reference has no prior range', async () => {
    const previousError = console.error;
    console.error = () => {};
    try {
      let activations = 0;
      const root = element('missing-state-ref', {
        hook() {
          activations++;
        },
      });
      predefine('missing-state-ref');
      const boundary = buildBoundary(0, 0, [root], { stateRef: 9 });

      enqueue(boundary.sentinel);
      await flush();

      assert.equal(activations, 0);
      assert.equal(__isHaltedForTests(), true);
      assertScaffoldCleaned(boundary);
      assert.equal(hasStreamingAttrs(root), false);
    } finally {
      console.error = previousError;
    }
  });

  test('boundary-hydrated event is opt-in via the debug flag', async () => {
    const b1 = buildMarkerless(0, 1, {});
    enqueue(b1.sentinel);
    await flush();
    assert.equal(boundaryEvents().length, 0, 'no event without the debug flag');

    // With the flag on, exactly one CustomEvent carrying {sequence, terminal}.
    __resetStreamingCoordinatorForTests();
    (globalThis as unknown as { window: { __WEBUI_STREAMING_DEBUG__: boolean } }).window.__WEBUI_STREAMING_DEBUG__ = true;
    const b2 = buildMarkerless(0, 1, {});
    enqueue(b2.sentinel);
    await flush();

    const evts = boundaryEvents();
    assert.equal(evts.length, 1);
    assert.deepEqual(evts[0].detail, {
      sequence: 0,
      terminal: true,
      kind: 'terminal',
    });
  });

  test('a slice budget yields between boundaries instead of hydrating in one task', async () => {
    (globalThis as unknown as { window: { __WEBUI_STREAMING_DEBUG__: boolean } })
      .window.__WEBUI_STREAMING_DEBUG__ = true;
    // Sub-millisecond, so the deadline is passed after every boundary and the
    // drain yields at each one. `performance.now()` is what makes this
    // expressible; `Date.now()`'s 1 ms resolution could never trip it.
    (globalThis as unknown as { window: { __WEBUI_STREAMING_SLICE_MS__: number } })
      .window.__WEBUI_STREAMING_SLICE_MS__ = 0.0001;

    const roots = ['a', 'b', 'c'].map((n) => element(`feed-${n}`, { hook() {} }));
    for (const n of ['a', 'b', 'c']) predefine(`feed-${n}`);

    // All four arrive together, as they would behind a coalescing proxy.
    for (let i = 0; i < 3; i++) {
      enqueue(buildBoundary(i, 0, [roots[i]], { state: {} }).sentinel);
    }
    enqueue(buildMarkerless(3, 1, {}).sentinel);

    await flush();
    assert.ok(
      boundaryEvents().length < 4,
      'the drain released the thread rather than committing all four in one task',
    );
    assert.equal(
      dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'),
      false,
      'the terminal does not settle while the queue is still draining',
    );

    await settle();

    assert.deepEqual(
      boundaryEvents().map((e) => (e.detail as { sequence: number }).sequence),
      [0, 1, 2, 3],
      'slicing preserves record order',
    );
    assert.equal(
      dispatchedEvents.filter((e) => e.type === 'webui:hydration-complete').length,
      1,
      'completion still fires exactly once, after the last boundary',
    );
  });

  test('a coordinator reset abandons an in-flight sliced drain', async () => {
    (globalThis as unknown as { window: { __WEBUI_STREAMING_SLICE_MS__: number } })
      .window.__WEBUI_STREAMING_SLICE_MS__ = 0.0001;

    const roots = ['x', 'y', 'z'].map((n) => element(`feed-${n}`, { hook() {} }));
    for (const n of ['x', 'y', 'z']) predefine(`feed-${n}`);
    for (let i = 0; i < 3; i++) {
      enqueue(buildBoundary(i, 0, [roots[i]], { state: {} }).sentinel);
    }
    enqueue(buildMarkerless(3, 1, {}).sentinel);

    await flush();
    __resetStreamingCoordinatorForTests();
    await settle();

    assert.equal(
      dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'),
      false,
      'the abandoned drain does not complete the superseded document',
    );
  });

  for (const resumeBeforeYield of [false, true]) {
    test(`time-sliced drain honors DPU fallback pause across yields (resumeBeforeYield=${resumeBeforeYield})`, async () => {
      (globalThis as unknown as { window: { __WEBUI_STREAMING_DEBUG__: boolean } })
        .window.__WEBUI_STREAMING_DEBUG__ = true;
      (globalThis as unknown as { window: { __WEBUI_STREAMING_SLICE_MS__: number } })
        .window.__WEBUI_STREAMING_SLICE_MS__ = 0.0001;

      const g = globalThis as unknown as { scheduler?: { yield?: () => Promise<void> } };
      const origScheduler = g.scheduler;
      let releaseFirstYield: (() => void) | undefined;
      let yieldCount = 0;
      g.scheduler = {
        yield: () => {
          yieldCount++;
          if (yieldCount === 1) {
            return new Promise<void>((resolve) => {
              releaseFirstYield = resolve;
            });
          }
          return Promise.resolve();
        },
      };

      try {
        const inlineRoot = element('slice-inline', { hook() {} });
        const deferredRoot = element('slice-deferred', { hook() {} });
        predefine('slice-inline', 'slice-deferred');

        // Inline boundary 0 starts draining and yields before terminal (seq 2).
        enqueue(buildBoundary(0, 0, [inlineRoot], { state: {} }).sentinel);
        enqueue(buildMarkerless(2, 1, {}).sentinel);

        await flush();
        assert.equal(yieldCount, 1, 'drain yielded after consuming seq 0');
        assert.deepEqual(
          boundaryEvents().map((e) => (e.detail as { sequence: number }).sequence),
          [0],
        );

        // Fallback load pauses while the slice is yielded; deferred boundary (seq 1)
        // is not yet in the queue when pause begins.
        configureDpuFallback(null, true);

        if (resumeBeforeYield) {
          // Fallback finishes BEFORE the yielded slice resumes: sorting must drop
          // already-consumed seq 0 (whose script was removed) and order [seq 1, seq 2].
          enqueue(buildBoundary(1, 0, [deferredRoot], { state: {}, instanceId: 1 }).sentinel);
          configureDpuFallback(null, false);
          releaseFirstYield!();
          await settle();
        } else {
          // Yielded slice resumes WHILE still paused: must NOT consume seq 2 yet!
          releaseFirstYield!();
          await flush();
          assert.equal(__isHaltedForTests(), false, 'must stay paused instead of halting on seq 2');
          assert.deepEqual(
            boundaryEvents().map((e) => (e.detail as { sequence: number }).sequence),
            [0],
          );
          enqueue(buildBoundary(1, 0, [deferredRoot], { state: {}, instanceId: 1 }).sentinel);
          configureDpuFallback(null, false);
          await settle();
        }

        assert.equal(__isHaltedForTests(), false);
        assert.deepEqual(
          boundaryEvents().map((e) => (e.detail as { sequence: number }).sequence),
          [0, 1, 2],
          'preserves exact wire order',
        );
        assert.equal(
          dispatchedEvents.filter((e) => e.type === 'webui:hydration-complete').length,
          1,
        );
      } finally {
        g.scheduler = origScheduler;
      }
    });
  }
  test('a state update commit is observable, not just checkpoints', async () => {
    (globalThis as unknown as { window: { __WEBUI_STREAMING_DEBUG__: boolean } })
      .window.__WEBUI_STREAMING_DEBUG__ = true;
    const panel = element('weather-panel', { hook() {}, setState() {} });
    predefine('weather-panel');

    const checkpoint = buildUpdatableBoundary(0, 0, [panel], {
      state: { status: 'loading' },
    });
    enqueue(checkpoint.sentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();

    assert.deepEqual(
      boundaryEvents().map((e) => (e.detail as { kind: string }).kind),
      ['checkpoint', 'update', 'terminal'],
      'the update commit reports its own signal',
    );
  });

  test('bare startStreaming() hydrates entry-document out-of-order boundaries without optional hooks and fails closed on span records', async () => {
    const savedSpans = streamingHooks.p;
    const savedStyles = streamingHooks.y;
    const savedStaticHosts = streamingHooks.h;
    const previousError = console.error;
    const errors: string[] = [];
    console.error = (...args: unknown[]) => errors.push(args.map(String).join(' '));
    try {
      streamingHooks.p = undefined;
      streamingHooks.y = undefined;
      streamingHooks.h = undefined;

      const hydrated: string[] = [];
      const b2Root = element('lite-fast', { hook() { hydrated.push('fast'); } });
      const b0Root = element('lite-slow', { hook() { hydrated.push('slow'); } });
      predefine('lite-fast', 'lite-slow');

      enqueue(buildBoundary(0, 2, [b2Root], { state: { slot: 2 }, instanceId: 2 }).sentinel);
      enqueue(buildBoundary(1, 0, [b0Root], { state: { slot: 0 }, instanceId: 0 }).sentinel);
      enqueue(buildMarkerless(2, 1, {}).sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), false);
      assert.deepEqual(hydrated, ['fast', 'slow']);
      assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), true);

      // A span completion record without streamingSpans() installed must fail closed.
      __resetStreamingCoordinatorForTests();
      const spanHost = element('lite-span', { hook() {} });
      predefine('lite-span');
      const span = buildSpanCompletion(0, 0, spanHost, { state: {} });
      enqueue(span.sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), true);
      assert.ok(errors.some((m) => m.includes('spans disabled')), `expected spans disabled error, got: ${errors.join('; ')}`);
    } finally {
      console.error = previousError;
      streamingHooks.p = savedSpans;
      streamingHooks.y = savedStyles;
      streamingHooks.h = savedStaticHosts;
    }
  });

  test('streaming bootstrap skips well-formed empty style deltas while preserving non-empty and malformed payloads', async () => {
    const { applyBoundaryBootstrap } = await import('./streaming-bootstrap.js');
    const savedStyles = streamingHooks.y;
    const previousBridge = styleCatalogContract.styleCatalogBridge;
    streamingHooks.y = undefined;
    if (styleCatalogContract.pendingCatalogStyles) styleCatalogContract.pendingCatalogStyles.length = 0;
    styleCatalogContract.installStyleCatalogBridge(undefined as never);
    try {
      for (const strategy of ['link', 'style', 'module'] as const) {
        applyBoundaryBootstrap({
          declarationId: 0,
          componentStyles: { version: 1, strategy, resources: {}, closures: {} },
        });
      }
      const queuedEmpty = (styleCatalogContract.pendingCatalogStyles ?? [])
        .filter((entry) => (entry[1] ?? document) === document);
      assert.equal(queuedEmpty.length, 0);

      const nonEmpty = { version: 1, strategy: 'link', resources: { a: { kind: 'link', href: 'a.css' } }, closures: {} };
      const malformed = { version: 2, strategy: 'link', resources: {}, closures: {} };
      const badStrategy = { version: 1, strategy: 'invalid', resources: {}, closures: {} };
      for (const componentStyles of [nonEmpty, malformed, badStrategy]) {
        applyBoundaryBootstrap({ declarationId: 0, componentStyles: componentStyles as never });
      }
      const queuedNonEmpty = (styleCatalogContract.pendingCatalogStyles ?? [])
        .filter((entry) => (entry[1] ?? document) === document);
      assert.equal(queuedNonEmpty.length, 3);
    } finally {
      if (styleCatalogContract.pendingCatalogStyles) styleCatalogContract.pendingCatalogStyles.length = 0;
      styleCatalogContract.installStyleCatalogBridge(previousBridge as never);
      streamingHooks.y = savedStyles;
    }
  });

  test('nonempty queued componentStyles survive terminal for a late style installer', async () => {
    const savedStyles = streamingHooks.y;
    const previousBridge = styleCatalogContract.styleCatalogBridge;
    streamingHooks.y = undefined;
    if (styleCatalogContract.pendingCatalogStyles) styleCatalogContract.pendingCatalogStyles.length = 0;
    styleCatalogContract.installStyleCatalogBridge(undefined as never);
    const panel = element('late-link-card', { hook() {} });
    predefine('late-link-card');
    const nonEmptyCatalog = {
      version: 1,
      strategy: 'link',
      resources: { 'late-link-card': { kind: 'link', href: '/late-link-card.css' } },
      closures: { 'late-link-card': ['late-link-card'] },
    };
    const emptyCatalog = { version: 1, strategy: 'link', resources: {}, closures: {} };
    try {
      enqueue(buildBoundary(0, 0, [panel], {
        styleInventory: '01',
        componentStyles: nonEmptyCatalog,
      }).sentinel);
      enqueue(buildBoundary(1, 0, [], {
        componentStyles: emptyCatalog,
      }).sentinel);
      enqueue(buildMarkerless(2, 1, {}).sentinel);
      await flush();

      assert.equal(__isHaltedForTests(), false);
      assert.equal(__getLifecycleStateForTests().completed, true);
      assert.equal(webuiGlobal().styleInventory, '01');

      const queued = (styleCatalogContract.pendingCatalogStyles ?? [])
        .filter((entry) => (entry[1] ?? document) === document)
        .map((entry) => entry[0]);
      assert.equal(queued.length, 1, 'terminal must retain nonempty queued catalogs and filter empty deltas');
      assert.deepEqual(queued[0], nonEmptyCatalog);

      const registered: unknown[] = [];
      styleCatalogContract.installStyleCatalogBridge([
        (v) => v as never,
        () => {},
        () => {},
        (v) => {
          registered.push(v);
          return v as never;
        },
        () => false,
        () => undefined,
      ]);
      assert.equal(styleCatalogContract.pendingCatalogStyles, undefined);
      assert.deepEqual(registered, [nonEmptyCatalog]);
    } finally {
      if (styleCatalogContract.pendingCatalogStyles) styleCatalogContract.pendingCatalogStyles.length = 0;
      styleCatalogContract.installStyleCatalogBridge(previousBridge as never);
      streamingHooks.y = savedStyles;
    }
  });

  test('every commit is marked in the performance timeline without a listener', async () => {
    // No debug flag: marks must not be gated on it, because a consumer that
    // loads after hydration cannot have registered a listener in time.
    performance.clearMarks();
    const panel = element('weather-panel', { hook() {}, setState() {} });
    predefine('weather-panel');

    const checkpoint = buildUpdatableBoundary(0, 0, [panel], {
      state: { status: 'loading' },
    });
    enqueue(checkpoint.sentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();

    assert.equal(boundaryEvents().length, 0, 'marks are not the debug event');
    assert.deepEqual(
      performance.getEntriesByType('mark').map((entry) => entry.name),
      ['webui:boundary:0', 'webui:boundary:0:update', 'webui:streaming:terminal'],
      'checkpoint, update, and terminal are each readable after the fact',
    );
    performance.clearMarks();
  });

  test('a malformed envelope halts and fully cleans its scaffold, keeping roots', async () => {
    let abandoned = 0;
    const root0 = element('my-root', {
      hook() {},
      abandon() { abandoned++; },
    });
    const b = buildRawBoundary(0, '[0,0,{', [root0]);

    enqueue(b.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true, 'invalid JSON must halt');
    // The rejected boundary leaves no discoverable payload/markers, but its
    // SSR root stays in the tree.
    assertScaffoldCleaned(b);
    assert.equal(abandoned, 1, 'fatal cleanup clears element-owned deferral');
    assert.equal(documentWalkCalls > 0, true, 'failure may perform a bounded document sweep');

    // A boundary enqueued after the halt is dropped and fully cleaned too.
    const later = buildBoundary(1, 0, [element('my-counter', { hook() {} })], { state: {} });
    enqueue(later.sentinel);
    await flush();
    assertScaffoldCleaned(later);
  });

  test('an out-of-order sequence halts and fully cleans its scaffold', async () => {
    // Expecting sequence 0, but the first boundary claims sequence 1.
    const b = buildBoundary(1, 0, [element('my-counter', { hook() {} })], { state: {} });
    enqueue(b.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true);
    assertScaffoldCleaned(b);
  });

  test('a missing start marker halts and cleans the end marker + payload', async () => {
    // End marker present but no matching start marker: reject + clean.
    const end = comment('/wb:0');
    const scriptEl = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([0, 0, 0, { declarationId: 0 }]),
    });
    const sentinel = element('webui-hydrate');
    const root = body();
    link(root, [end, scriptEl, sentinel]);

    enqueue(sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true, 'missing start marker must halt');
    assert.equal(sentinel.parentNode, null, 'sentinel removed');
    assert.equal(scriptEl.parentNode, null, 'payload script removed');
    assert.equal(end.parentNode, null, 'orphan end marker removed');
  });

  test('a missing end marker halts and releases roots instead of accepting a markerless checkpoint', async () => {
    const root0 = element('my-missing-end', { hook() {} });
    const b = buildBoundary(0, 0, [root0], { state: {} });
    b.endMarker?.remove();

    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), true, 'a nonterminal checkpoint must have an end marker');
    assertScaffoldCleaned(b);
    assert.equal(hasWs(root0), false, 'the orphaned boundary root must not remain deferred');
  });

  test('one root activation failure is isolated; later roots still activate', async () => {
    const activated: string[] = [];
    const bad = element('my-bad', {
      hook() {
        throw new Error('mount failed');
      },
    });
    const good = element('my-good', { hook() { activated.push('my-good'); } });
    const b = buildBoundary(0, 0, [bad, good], { state: {} });

    predefine('my-bad', 'my-good');
    enqueue(b.sentinel);
    await flush();

    assert.deepEqual(activated, ['my-good'], 'later root activates despite earlier failure');
    assert.equal(__isHaltedForTests(), false, 'a component mount failure must not halt the stream');
    assert.equal(b.sentinel.parentNode, null, 'scaffolding still removed');
  });

  test('a markerless terminal boundary commits without activation', async () => {
    const b = buildMarkerless(0, 1, {});
    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), false);
    assert.equal(b.sentinel.parentNode, null, 'sentinel removed');
    assert.equal(b.scriptEl.parentNode, null, 'payload script removed');
  });

  test('a marker-bearing terminal boundary is rejected', async () => {
    const b = buildBoundary(0, 1, [], {});
    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assertScaffoldCleaned(b);
  });

  test('registers and completes a component span with no prior boundary', async () => {
    const states: Array<Record<string, unknown> | undefined> = [];
    const host = element('zero-span-host', {
      hook(state) {
        states.push(state);
      },
    });
    const span = buildSpanCompletion(0, 0, host, {
      state: { scope: 'zero' },
    });
    predefine('zero-span-host');

    enqueue(span.sentinel);
    await flush();

    assert.deepEqual(states, [{ scope: 'zero' }]);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(hasStreamingAttrs(host), false);
    assertScaffoldCleaned(span);
    assert.equal(documentWalkCalls, 0, 'completion discovery stays range-local');

    enqueue(buildMarkerless(1, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('registers nested zero-occurrence spans outer-first and completes them inner-first', async () => {
    const order: string[] = [];
    let outerActive = false;
    const inner = element('zero-inner-host', {
      hook() {
        if (!outerActive) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('inner');
        return ACTIVATION_ACTIVATED;
      },
    });
    const outer = element('zero-outer-host', {
      hook() {
        outerActive = true;
        order.push('outer');
      },
    });
    inner.setAttribute('data-ws', '');
    inner.setAttribute('data-ws-span', '1');
    outer.setAttribute('data-ws', '');
    outer.setAttribute('data-ws-span', '0');

    const innerStart = comment('ws:1');
    const innerEnd = comment('/ws:1');
    const innerScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        0,
        3,
        1,
        currentCheckpointPayload({ state: { scope: 'inner' } }),
      ]),
    });
    const innerSentinel = element('webui-hydrate');
    link(outer, [
      innerStart,
      inner,
      innerEnd,
      innerScript,
      innerSentinel,
    ]);

    const outerStart = comment('ws:0');
    const outerEnd = comment('/ws:0');
    const outerScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        1,
        3,
        0,
        currentCheckpointPayload({ state: { scope: 'outer' } }),
      ]),
    });
    const outerSentinel = element('webui-hydrate');
    const root = body();
    link(root, [
      outerStart,
      outer,
      outerEnd,
      outerScript,
      outerSentinel,
    ]);
    predefine('zero-inner-host', 'zero-outer-host');

    enqueue(innerSentinel);
    await flush();
    assert.deepEqual(order, [], 'the inner host remains behind the outer barrier');
    assert.equal(__openSpanCountForTests(), 1);

    enqueue(outerSentinel);
    await flush();
    assert.deepEqual(order, ['outer', 'inner']);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(hasStreamingAttrs(inner), false);
    assert.equal(hasStreamingAttrs(outer), false);
    assert.equal(documentWalkCalls, 0, 'nested discovery stays range-local');

    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('fails closed when a zero-occurrence span host declares another ID', async () => {
    let activations = 0;
    const host = element('malformed-zero-span', {
      hook() {
        activations++;
      },
    });
    const span = buildSpanCompletion(0, 0, host, { state: {} });
    host.setAttribute('data-ws-span', '1');
    predefine('malformed-zero-span');

    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(span.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    assert.equal(__isHaltedForTests(), true);
    assert.equal(activations, 0);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(hasStreamingAttrs(host), false);
    assertScaffoldCleaned(span);
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('keeps later checkpoint span numbering gapless after a zero-occurrence completion', async () => {
    const order: string[] = [];
    const zeroHost = element('first-zero-span', {
      hook() {
        order.push('zero');
      },
    });
    const zero = buildSpanCompletion(0, 0, zeroHost, {
      state: { scope: 'zero' },
    });
    predefine('first-zero-span');
    enqueue(zero.sentinel);
    await flush();

    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('later-span-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('later-span-parent', {
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    const later = buildSpanScenario(parent, child, {
      spanId: 1,
      boundarySequence: 1,
      spanSequence: 2,
    });
    predefine('later-span-child', 'later-span-parent');

    enqueue(later.boundarySentinel);
    await flush();
    assert.deepEqual(order, ['zero', 'child']);
    assert.equal(__openSpanCountForTests(), 1);
    assert.equal(__isHaltedForTests(), false);

    enqueue(later.spanSentinel);
    await flush();
    assert.deepEqual(order, ['zero', 'child', 'parent']);
    assert.equal(__openSpanCountForTests(), 0);

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('activates a marked child before its spanning parent closes, then completes the parent exactly once', async () => {
    const order: string[] = [];
    const childStates: Array<Record<string, unknown> | undefined> = [];
    const parentStates: Array<Record<string, unknown> | undefined> = [];
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('early-child', {
      hook(state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        childStates.push(state);
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('spanning-parent', {
      hook(state) {
        parentActive = true;
        order.push('parent');
        parentStates.push(state);
      },
    });
    const scenario = buildSpanScenario(parent, child);
    predefine('early-child', 'spanning-parent');

    enqueue(scenario.boundarySentinel);
    await flush();

    assert.deepEqual(order, ['child']);
    assert.deepEqual(childStates, [{ scope: 'child' }]);
    assert.equal(__openSpanCountForTests(), 1);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
    assert.equal(hasStreamingAttrs(child), false);
    assert.equal(hasStreamingAttrs(parent), true);
    assert.equal(webuiGlobal().declarationId, undefined);
    assert.equal(webuiGlobal().enclosingSpanInstanceId, undefined);
    assert.equal(documentWalkCalls, 0, 'valid early commits stay root-local');

    enqueue(scenario.spanSentinel);
    await flush();

    assert.deepEqual(order, ['child', 'parent']);
    assert.deepEqual(parentStates, [{ scope: 'parent' }]);
    assert.deepEqual(childStates, [{ scope: 'child' }], 'parent completion does not rehydrate the early child');
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(hasStreamingAttrs(parent), false);
    assert.equal(scenario.spanStart.parentNode, null);
    assert.equal(scenario.spanEnd.parentNode, null);
    assert.equal(scenario.spanScript.parentNode, null);
    assert.equal(scenario.spanSentinel.parentNode, null);

    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('walks past an anchor ancestor with a string host property to find its enclosing span', async () => {
    const order: string[] = [];
    let parentActive = false;
    let parent!: FakeElement;
    const child = element('anchor-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('anchor-parent', {
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    const scenario = buildSpanScenario(parent, child, { enclosingMarker: 0 });
    // Real HTMLAnchorElement / HTMLAreaElement expose a non-empty string `.host`.
    const linkEl = element('a', { attrs: { href: 'https://example.com/item' } });
    (linkEl as unknown as { host: string }).host = 'example.com';
    link(linkEl, [
      scenario.boundaryStart,
      child,
      scenario.boundaryEnd,
      scenario.boundaryScript,
      scenario.boundarySentinel,
    ]);
    link(parent, [linkEl]);
    predefine('anchor-child', 'anchor-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.deepEqual(order, ['child']);
    assert.equal(__openSpanCountForTests(), 1);

    enqueue(scenario.spanSentinel);
    await flush();
    assert.deepEqual(order, ['child', 'parent']);
    assert.equal(__openSpanCountForTests(), 0);
  });

  test('keeps an unmarked or mismatched early child behind the ancestor barrier', async () => {
    const order: string[] = [];
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('mismatch-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('mismatch-parent', {
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    const scenario = buildSpanScenario(parent, child, {
      enclosingMarker: 1,
    });
    const unmarked = element('unmarked-child', {
      hook() {
        if (!parentActive) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('unmarked');
        return ACTIVATION_ACTIVATED;
      },
    });
    unmarked.setAttribute('data-ws', '');
    link(parent, [
      scenario.boundaryStart,
      child,
      unmarked,
      scenario.boundaryEnd,
      scenario.boundaryScript,
      scenario.boundarySentinel,
    ]);
    predefine('mismatch-child', 'unmarked-child', 'mismatch-parent');

    enqueue(scenario.boundarySentinel);
    await flush();

    assert.deepEqual(order, []);
    assert.equal(__pendingBarrierRootCountForTests(), 2);
    assert.equal(hasStreamingAttrs(child), true);
    assert.equal(hasStreamingAttrs(unmarked), true);

    enqueue(scenario.spanSentinel);
    await flush();

    assert.deepEqual(order, ['parent', 'child', 'unmarked']);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
    assert.equal(hasStreamingAttrs(child), false);
    assert.equal(hasStreamingAttrs(unmarked), false);
    assert.equal(__isHaltedForTests(), false);
  });

  test('activates the retained subtree of a barrier-deferred root after release', async () => {
    const order: string[] = [];
    let parentActive = false;
    let parent!: FakeElement;
    const nested = element('barrier-nested-root', {
      hook() {
        order.push('nested');
        return ACTIVATION_ACTIVATED;
      },
    });
    nested.setAttribute('data-ws', '');
    const child = element('barrier-outer-root', {
      hook() {
        if (!parentActive) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
      children: [nested],
    });
    parent = element('barrier-span-parent', {
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    // `enclosingMarker: 1` mismatches span 0, so the outer child is retained
    // behind the barrier and the coordinator's walk skips its whole subtree.
    const scenario = buildSpanScenario(parent, child, { enclosingMarker: 1 });
    predefine(
      'barrier-outer-root',
      'barrier-nested-root',
      'barrier-span-parent',
    );

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.deepEqual(order, []);
    assert.equal(__pendingBarrierRootCountForTests(), 1);
    assert.equal(hasWs(nested), true, 'the skipped descendant stays marked');

    enqueue(scenario.spanSentinel);
    await flush();

    assert.deepEqual(
      order,
      ['parent', 'child', 'nested'],
      'the released root activates its own retained subtree, parent-first',
    );
    assert.equal(hasWs(nested), false);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
    assert.equal(__isHaltedForTests(), false);
  });

  test('updates a live early child by BoundaryInstanceId before parent completion', async () => {
    const activations: Array<Record<string, unknown> | undefined> = [];
    const updates: Array<Record<string, unknown>> = [];
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('updatable-early-child', {
      hook(state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        activations.push(state);
        return ACTIVATION_ACTIVATED;
      },
      setState(state) {
        updates.push(state);
      },
    });
    parent = element('updatable-span-parent', {
      hook() {
        parentActive = true;
      },
    });
    const scenario = buildSpanScenario(parent, child, {
      updatable: true,
      spanSequence: 2,
    });
    predefine('updatable-early-child', 'updatable-span-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();

    assert.deepEqual(activations, [{ scope: 'child' }]);
    assert.deepEqual(updates, [{ status: 'ready' }]);
    assert.deepEqual(__streamingRetentionStateForTests(), [1, 1]);

    enqueue(scenario.spanSentinel);
    await flush();
    assert.deepEqual(activations, [{ scope: 'child' }], 'span completion does not duplicate activation');
    assert.deepEqual(updates, [{ status: 'ready' }]);

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
  });

  test('replays an update once when an undefined early child defines before span completion', async () => {
    const childActivations: Array<Record<string, unknown> | undefined> = [];
    const childUpdates: Array<Record<string, unknown>> = [];
    const bypasses: Array<FakeElement | undefined> = [];
    let parentActivations = 0;
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('late-early-child', {
      hook(state, bypassAncestor) {
        bypasses.push(bypassAncestor);
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        childActivations.push(state);
        return ACTIVATION_ACTIVATED;
      },
      setState(state) {
        childUpdates.push(state);
      },
    });
    parent = element('late-early-parent', {
      hook() {
        parentActive = true;
        parentActivations++;
      },
    });
    const scenario = buildSpanScenario(parent, child, {
      updatable: true,
      spanSequence: 2,
    });
    predefine('late-early-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.equal(__pendingUndefinedRootCountForTests(), 1);
    assert.deepEqual(__streamingRetentionStateForTests(), [1, 1]);

    enqueue(buildStateUpdate(1, 0, { status: 'ready' }).sentinel);
    await flush();
    assert.deepEqual(childUpdates, []);

    defineTag('late-early-child');
    await flush();
    assert.deepEqual(bypasses, [parent], 'the pending root retains its enclosing-span bypass');
    assert.deepEqual(childActivations, [{ scope: 'child' }]);
    assert.deepEqual(plainPatches(childUpdates), [{ status: 'ready' }]);
    assert.equal(parentActivations, 0, 'the child activates while its parent span is unfinished');

    enqueue(scenario.spanSentinel);
    await flush();
    assert.equal(parentActivations, 1);
    assert.deepEqual(
      childActivations,
      [{ scope: 'child' }],
      'span completion must not rehydrate the already-live child',
    );
    assert.deepEqual(
      plainPatches(childUpdates),
      [{ status: 'ready' }],
      'span completion must not overwrite or replay the newer update',
    );

    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.deepEqual(__streamingRetentionStateForTests(), [0, 0]);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(hasPending(child), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('resolves a nested light-DOM boundary inside its actual component render root', async () => {
    const order: string[] = [];
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('light-span-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('light-span-parent', {
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    const scenario = buildSpanScenario(parent, child, {
      nestedLight: true,
    });
    predefine('light-span-child', 'light-span-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    enqueue(scenario.spanSentinel);
    await flush();

    assert.deepEqual(order, ['child', 'parent']);
    assert.equal(documentWalkCalls, 0);
    assert.equal(__isHaltedForTests(), false);
  });

  test('completes nested light-DOM component spans parent-first with only one barrier bypassed', async () => {
    const order: string[] = [];
    let outerActive = false;
    let innerActive = false;
    let inner!: FakeElement;
    let child!: FakeElement;
    child = element('nested-span-child', {
      hook(_state, bypassAncestor) {
        const bypassesInner = bypassAncestor === inner;
        if ((!innerActive && !bypassesInner) || !outerActive) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    inner = element('nested-inner-parent', {
      hook() {
        if (!outerActive) return ACTIVATION_ANCESTOR_BARRIER;
        innerActive = true;
        order.push('inner');
        return ACTIVATION_ACTIVATED;
      },
    });
    const outer = element('nested-outer-parent', {
      hook() {
        outerActive = true;
        order.push('outer');
      },
    });
    outer.setAttribute('data-ws', '');
    outer.setAttribute('data-ws-span', '0');
    inner.setAttribute('data-ws', '');
    inner.setAttribute('data-ws-span', '1');
    child.setAttribute('data-ws', '');
    child.setAttribute('data-ws-enclosing', '1');

    const boundaryStart = comment('wb:0');
    const boundaryEnd = comment('/wb:0');
    const boundaryScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        0,
        0,
        0,
        currentCheckpointPayload({
          declarationId: 12,
          enclosingSpanInstanceId: 1,
          state: { scope: 'child' },
        }),
      ]),
    });
    const boundarySentinel = element('webui-hydrate');
    link(inner, [
      boundaryStart,
      child,
      boundaryEnd,
      boundaryScript,
      boundarySentinel,
    ]);

    const innerStart = comment('ws:1');
    const innerEnd = comment('/ws:1');
    const innerScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        1,
        3,
        1,
        currentCheckpointPayload({ state: { scope: 'inner' } }),
      ]),
    });
    const innerSentinel = element('webui-hydrate');
    link(outer, [
      innerStart,
      inner,
      innerEnd,
      innerScript,
      innerSentinel,
    ]);

    const outerStart = comment('ws:0');
    const outerEnd = comment('/ws:0');
    const outerScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        2,
        3,
        0,
        currentCheckpointPayload({ state: { scope: 'outer' } }),
      ]),
    });
    const outerSentinel = element('webui-hydrate');
    const root = body();
    link(root, [
      outerStart,
      outer,
      outerEnd,
      outerScript,
      outerSentinel,
    ]);
    predefine(
      'nested-span-child',
      'nested-inner-parent',
      'nested-outer-parent',
    );

    enqueue(boundarySentinel);
    await flush();
    assert.deepEqual(order, [], 'the marker bypasses inner, not outer');
    assert.equal(__openSpanCountForTests(), 2);

    enqueue(innerSentinel);
    await flush();
    assert.deepEqual(order, [], 'inner completion remains behind outer');
    assert.equal(__openSpanCountForTests(), 1);

    enqueue(outerSentinel);
    await flush();
    assert.deepEqual(order, ['outer', 'inner', 'child']);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(documentWalkCalls, 0);
  });

  test('resolves an early boundary inside an open declarative shadow root', async () => {
    const order: string[] = [];
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('shadow-span-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        order.push('child');
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('shadow-span-parent', {
      shadowChildren: [],
      hook() {
        parentActive = true;
        order.push('parent');
      },
    });
    const scenario = buildSpanScenario(parent, child);
    predefine('shadow-span-child', 'shadow-span-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    enqueue(scenario.spanSentinel);
    await flush();

    assert.deepEqual(order, ['child', 'parent']);
    assert.equal(documentWalkCalls, 0);
    assert.equal(hasStreamingAttrs(child), false);
    assert.equal(hasStreamingAttrs(parent), false);
  });

  test('span truncation releases open-span state, markers, and compiler attributes', async () => {
    __installTruncationGuardForTests();
    let parentActive = false;
    let parent!: FakeElement;
    let child!: FakeElement;
    child = element('truncated-span-child', {
      hook(_state, bypassAncestor) {
        if (!parentActive && bypassAncestor !== parent) return ACTIVATION_ANCESTOR_BARRIER;
        return ACTIVATION_ACTIVATED;
      },
    });
    parent = element('truncated-span-parent', {
      hook() {
        parentActive = true;
      },
    });
    const scenario = buildSpanScenario(parent, child, {
      includeCompletion: false,
    });
    predefine('truncated-span-child', 'truncated-span-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.equal(__openSpanCountForTests(), 1);
    assert.equal(scenario.spanStart.parentNode, scenario.root);

    fireDomContentLoaded();
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
    assert.equal(scenario.spanStart.parentNode, null);
    assert.equal(hasStreamingAttrs(parent), false);
    assert.equal(hasStreamingAttrs(child), false);
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('enclosing Light-DOM shell hydrates early while parked child span resolves B -> C -> A out of order', async () => {
    const events: string[] = [];
    let shellHydrated = false;
    let pageHydrated = false;
    let pageState: Record<string, unknown> | undefined;

    const shell = element('light-app-shell', {
      hook(state) {
        shellHydrated = true;
        events.push(`shell:${String(state?.appTitle ?? '')}`);
      },
    });
    const page = element('light-home-page', {
      hook(state) {
        pageHydrated = true;
        pageState = state;
        events.push(`page:${String(state?.heading ?? '')}:${String(state?.note ?? '')}`);
      },
    });
    const widgetA = element('slot-widget-a', {
      hook(state, bypassAncestor) {
        if (!shellHydrated) return ACTIVATION_ANCESTOR_BARRIER;
        if (!pageHydrated && bypassAncestor !== page) return ACTIVATION_ANCESTOR_BARRIER;
        events.push(`a:${String(state?.label ?? '')}`);
        return ACTIVATION_ACTIVATED;
      },
    });
    const widgetB = element('slot-widget-b', {
      hook(state, bypassAncestor) {
        if (!shellHydrated) return ACTIVATION_ANCESTOR_BARRIER;
        if (!pageHydrated && bypassAncestor !== page) return ACTIVATION_ANCESTOR_BARRIER;
        events.push(`b:${String(state?.label ?? '')}`);
        return ACTIVATION_ACTIVATED;
      },
    });

    shell.setAttribute('data-ws', '');
    shell.setAttribute('data-ws-span', '0');
    page.setAttribute('data-ws', '');
    page.setAttribute('data-ws-span', '1');
    widgetA.setAttribute('data-ws', '');
    widgetA.setAttribute('data-ws-enclosing', '1');
    widgetB.setAttribute('data-ws', '');
    widgetB.setAttribute('data-ws-enclosing', '1');

    const root = body();
    const outlet = element('main');
    const pageStart = comment('ws:1');
    const pageEnd = comment('/ws:1');
    const pageScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        0,
        3,
        1,
        currentCheckpointPayload({
          pendingDeferred: 3,
          state: { heading: 'Home' },
        }),
      ]),
    });
    const pageSentinel = element('webui-hydrate');
    link(outlet, [pageStart, page, pageEnd, pageScript, pageSentinel]);
    link(shell, [outlet]);

    const shellStart = comment('ws:0');
    const shellEnd = comment('/ws:0');
    const shellScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        1,
        3,
        0,
        currentCheckpointPayload({
          state: { appTitle: 'Workspace' },
        }),
      ]),
    });
    const shellSentinel = element('webui-hydrate');
    link(root, [shellStart, shell, shellEnd, shellScript, shellSentinel]);

    predefine('light-app-shell', 'light-home-page', 'slot-widget-a', 'slot-widget-b');

    // Chunk 1: page span parks (pendingDeferred=3), then shell span hydrates EARLY!
    enqueue(pageSentinel);
    enqueue(shellSentinel);
    await flush();

    assert.equal(shellHydrated, true, 'enclosing shell must hydrate before deferred slots resolve');
    assert.equal(pageHydrated, false, 'direct-owner page span stays parked while deferred slots remain');
    assert.equal(__openSpanCountForTests(), 1, 'one parked span remains tracked');
    assert.equal(hasStreamingAttrs(shell), false);
    assert.equal(page.getAttribute('data-ws-span'), '1');
    assert.deepEqual(events, ['shell:Workspace']);

    const pageChildren: FakeNode[] = [];
    // Helper to patch one deferred boundary inside `page` and enqueue its sentinel
    const patchSlot = (
      seq: number,
      boundaryId: number,
      nodes: FakeNode[],
      state: Record<string, unknown>,
    ): FakeElement => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          seq,
          0,
          boundaryId,
          currentCheckpointPayload({
            declarationId: boundaryId,
            enclosingSpanInstanceId: 1,
            state,
          }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, ...nodes, end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // Resolve out-of-order: B (1) -> C (2, plain HTML) -> A (0)
    enqueue(patchSlot(2, 1, [widgetB], { label: 'B' }));
    await flush();
    assert.deepEqual(events, ['shell:Workspace', 'b:B']);
    assert.equal(pageHydrated, false);
    assert.equal(__openSpanCountForTests(), 1);

    const plainC = element('p');
    enqueue(patchSlot(3, 2, [plainC], { note: 'C' }));
    await flush();
    assert.deepEqual(events, ['shell:Workspace', 'b:B']);
    assert.equal(pageHydrated, false);
    assert.equal(__openSpanCountForTests(), 1);

    enqueue(patchSlot(4, 0, [widgetA], { label: 'A' }));
    await flush();
    assert.equal(pageHydrated, true, 'page must hydrate once its last deferred boundary resolves');
    assert.equal(__openSpanCountForTests(), 0, 'parked span released with zero retained refs');
    assert.equal(hasStreamingAttrs(page), false);
    assert.equal(hasStreamingAttrs(widgetA), false);
    assert.equal(hasStreamingAttrs(widgetB), false);
    assert.deepEqual(events, ['shell:Workspace', 'b:B', 'a:A', 'page:Home:C']);
    assert.deepEqual(pageState, { heading: 'Home', label: 'A', note: 'C' });

    const terminal = buildMarkerless(5, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('terminal rejects unresolved parked spans and cleans up span attributes', async () => {
    const page = element('unresolved-parked-page', { hook() {} });
    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 1, state: {} });
    predefine('unresolved-parked-page');

    enqueue(span.sentinel);
    await flush();
    assert.equal(__openSpanCountForTests(), 1);

    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true);
    assert.equal(__openSpanCountForTests(), 0);
    assert.equal(page.hasAttribute('data-ws-span'), false);
  });

  test('rejects malformed pendingDeferred counts (0, fractional, and above cap)', async () => {
    for (const bad of [0, -1, 1.5, 513]) {
      __resetStreamingCoordinatorForTests();
      const page = element('bad-pending-page', { hook() {} });
      const span = buildSpanCompletion(0, 0, page, { pendingDeferred: bad, state: {} });
      predefine('bad-pending-page');
      enqueue(span.sentinel);
      await flush();
      assert.equal(__isHaltedForTests(), true, `pendingDeferred=${String(bad)} must halt`);
      assert.equal(__openSpanCountForTests(), 0);
    }
  });

  test('updatable owner-only deferred boundary replays updates received while parked and after owner hydrates', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const updates: Array<Record<string, unknown>> = [];
    const page = element('updatable-owner-page', {
      hook(state) {
        hydratedState = state;
      },
      setState(patch) {
        updates.push({ ...patch });
      },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 2,
      state: { heading: 'Home', noteText: 'Initial' },
    });
    predefine('updatable-owner-page');
    enqueue(span.sentinel);
    await flush();
    assert.equal(hydratedState, undefined);

    const pageChildren: FakeNode[] = [];
    const appendSlot = (
      seq: number,
      kind: 0 | 1,
      boundaryId: number,
      state: Record<string, unknown>,
    ): FakeElement => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          seq,
          kind,
          boundaryId,
          currentCheckpointPayload({
            declarationId: boundaryId,
            enclosingSpanInstanceId: 0,
            state,
          }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Updatable owner-only boundary (id=1, no inner custom elements) commits while owner stays parked:
    enqueue(appendSlot(1, 1, 1, { noteText: 'First' }));
    await flush();
    assert.equal(hydratedState, undefined);

    // 2. State update arrives for boundary 1 WHILE owner is still parked:
    const parkedPatch = buildStateUpdate(2, 1, { noteText: 'PatchedWhileParked' });
    enqueue(parkedPatch.sentinel);
    await flush();
    assert.equal(hydratedState, undefined);
    assert.deepEqual(updates, []);

    // 3. Final deferred boundary (id=0) commits -> owner unparks, hydrates, and replays the parked update via setState()!
    enqueue(appendSlot(3, 0, 0, { heading: 'Loaded' }));
    await flush();
    assert.deepEqual(hydratedState, { heading: 'Loaded', noteText: 'First' });
    assert.deepEqual(updates, [{ noteText: 'PatchedWhileParked' }]);

    // 4. Another state update arrives for boundary 1 AFTER owner hydrated -> live setState() receives it!
    const livePatch = buildStateUpdate(4, 1, { noteText: 'PatchedAfterHydrate' });
    enqueue(livePatch.sentinel);
    await flush();
    assert.deepEqual(updates, [
      { noteText: 'PatchedWhileParked' },
      { noteText: 'PatchedAfterHydrate' },
    ]);

    const terminal = buildMarkerless(5, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('updatable owner-only deferred boundary replays updates when owner defines AFTER unparking', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const updates: Array<Record<string, unknown>> = [];
    const page = element('late-defined-owner-page', {
      hook(state) {
        hydratedState = state;
      },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 2,
      state: { heading: 'Home', noteText: 'Initial' },
    });
    // Deliberately NOT pre-defined yet!
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (
      seq: number,
      kind: 0 | 1,
      boundaryId: number,
      state: Record<string, unknown>,
    ): FakeElement => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          seq,
          kind,
          boundaryId,
          currentCheckpointPayload({
            declarationId: boundaryId,
            enclosingSpanInstanceId: 0,
            state,
          }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Updatable owner-only boundary commits while owner is parked & undefined:
    enqueue(appendSlot(1, 1, 1, { noteText: 'First' }));
    await flush();
    enqueue(buildStateUpdate(2, 1, { noteText: 'WhileParked' }).sentinel);
    await flush();

    // 2. Final deferred boundary unparks owner while STILL undefined:
    enqueue(appendSlot(3, 0, 0, { heading: 'Loaded' }));
    await flush();
    assert.equal(hydratedState, undefined);

    // 3. Another update arrives AFTER unparking, BEFORE customElements.define():
    enqueue(buildStateUpdate(4, 1, { noteText: 'AfterUnparkBeforeDefine' }).sentinel);
    await flush();
    assert.deepEqual(updates, []);

    // 4. Owner custom element now defines (gaining setState on upgrade):
    const pageUpdates: Array<Record<string, unknown>> = updates;
    (page as unknown as { setState: (p: Record<string, unknown>) => void }).setState = (p) => {
      pageUpdates.push({ ...p });
    };
    defineTag('late-defined-owner-page');
    await flush();
    await flush();

    assert.deepEqual(hydratedState, { heading: 'Loaded', noteText: 'First' });
    assert.deepEqual(pageUpdates, [{ noteText: 'AfterUnparkBeforeDefine' }]);

    // 5. Subsequent update BEFORE terminal hits live setState():
    enqueue(buildStateUpdate(5, 1, { noteText: 'AfterDefine' }).sentinel);
    await flush();
    assert.deepEqual(pageUpdates, [
      { noteText: 'AfterUnparkBeforeDefine' },
      { noteText: 'AfterDefine' },
    ]);

    enqueue(buildMarkerless(6, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('interleaved updates across updatable deferred siblings preserve wire-order LWW and isolate late-defined sibling widgets', async () => {
    const ownerPatches: Array<Record<string, unknown>> = [];
    const widgetBPatches: Array<Record<string, unknown>> = [];
    const page = element('lww-owner-page', {
      hook() {},
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const widgetB = element('late-sibling-widget-b', {
      hook(_s, bypass) {
        return bypass === page ? ACTIVATION_ACTIVATED : ACTIVATION_ANCESTOR_BARRIER;
      },
      setState(p) { widgetBPatches.push({ ...p }); },
    });
    widgetB.setAttribute('data-ws', '');
    widgetB.setAttribute('data-ws-enclosing', '0');

    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 3, state: { title: 'init' } });
    predefine('lww-owner-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (seq: number, kind: 0 | 1, boundaryId: number, nodes: FakeNode[], state: Record<string, unknown>) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([seq, kind, boundaryId, currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, state })]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, ...nodes, end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // Commit updatable A (id=0) and updatable B (id=1, with undefined widgetB) while C (id=2) keeps owner parked:
    enqueue(appendSlot(1, 1, 0, [element('p')], { title: 'a0' }));
    enqueue(appendSlot(2, 1, 1, [widgetB], { title: 'b0' }));
    await flush();

    // Interleaved wire updates: A='older', then B='newer'
    enqueue(buildStateUpdate(3, 0, { title: 'older', onlyA: 1 }).sentinel);
    enqueue(buildStateUpdate(4, 1, { title: 'newer', onlyB: 2 }).sentinel);
    await flush();

    // Define widgetB: it must receive ONLY B's patch, never A's `onlyA`!
    defineTag('late-sibling-widget-b');
    await flush();
    assert.deepEqual(widgetBPatches, [{ title: 'newer', onlyB: 2 }]);

    // Commit C (id=2) -> unparks owner with wire-order LWW (`title: 'newer'` wins over A's `'older'`!):
    enqueue(appendSlot(5, 0, 2, [element('p')], {}));
    await flush();
    assert.deepEqual(ownerPatches, [{ title: 'newer', onlyA: 1, onlyB: 2 }]);

    enqueue(buildMarkerless(6, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('subsequent deferred checkpoint supersedes older queued owner-mirror update keys', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('reconcile-owner-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 2, state: { title: 'shell', count: 1 } });
    predefine('reconcile-owner-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (seq: number, kind: 0 | 1, boundaryId: number, state: Record<string, unknown>) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([seq, kind, boundaryId, currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, state })]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Slot A commits as updatable while slot B keeps owner parked:
    enqueue(appendSlot(1, 1, 0, { title: 'init-A', count: 1 }));
    await flush();
    // 2. State update arrives for slot A updating both `title` and `count`:
    enqueue(buildStateUpdate(2, 0, { title: 'updated-A', count: 2 }).sentinel);
    await flush();
    // 3. Slot B resolves later with newer `title: 'new-B'` and unparks owner:
    enqueue(appendSlot(3, 0, 1, { title: 'new-B' }));
    await flush();

    assert.deepEqual(hydratedState, { title: 'new-B', count: 1 });
    assert.deepEqual(ownerPatches, [{ count: 2 }]);

    // 4. Subsequent live update after unpark still applies cleanly:
    enqueue(buildStateUpdate(4, 0, { title: 'live-A' }).sentinel);
    await flush();
    assert.deepEqual(ownerPatches, [{ count: 2 }, { title: 'live-A' }]);

    enqueue(buildMarkerless(5, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('subsequent deferred checkpoint clears fully superseded owner-mirror patch without empty setState replay', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('reconcile-empty-owner-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 2, state: { title: 'shell' } });
    predefine('reconcile-empty-owner-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (seq: number, kind: 0 | 1, boundaryId: number, state: Record<string, unknown>) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([seq, kind, boundaryId, currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, state })]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    enqueue(appendSlot(1, 1, 0, { title: 'init-A' }));
    await flush();
    enqueue(buildStateUpdate(2, 0, { title: 'updated-A' }).sentinel);
    await flush();
    enqueue(appendSlot(3, 0, 1, { title: 'new-B' }));
    await flush();

    assert.deepEqual(hydratedState, { title: 'new-B' });
    assert.deepEqual(ownerPatches, []);

    enqueue(buildStateUpdate(4, 0, { title: 'live-A' }).sentinel);
    await flush();
    assert.deepEqual(ownerPatches, [{ title: 'live-A' }]);

    enqueue(buildMarkerless(5, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('deferred stateRef without delta (resume_current) and partial stateDelta preserve parked owner queued updates', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('resume-current-owner-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 3,
      state: { title: 'shell', count: 0, meta: { rev: 0 } },
    });
    predefine('resume-current-owner-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (
      seq: number,
      kind: 0 | 1,
      boundaryId: number,
      extra: Record<string, unknown>,
    ) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          seq,
          kind,
          boundaryId,
          currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, ...extra }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Slot A commits as updatable with count: 1 and nested meta:
    enqueue(appendSlot(1, 1, 0, { stateRef: 0, stateDelta: { count: 1, meta: { rev: 1 } } }));
    await flush();
    // 2. Host calls update(A, { title: 'updated-A', count: 2, meta: { rev: 2 } }) while owner is parked:
    enqueue(buildStateUpdate(2, 0, { title: 'updated-A', count: 2, meta: { rev: 2 } }).sentinel);
    await flush();
    // 3. Slot B commits with partial stateDelta changing only `title` (inheriting `count: 1` & `meta: { rev: 1 }` via stateRef):
    enqueue(appendSlot(3, 0, 1, { stateRef: 1, stateDelta: { title: 'new-B' } }));
    await flush();
    // 4. Slot C commits via resume_current (stateRef to seq 3, empty/omitted stateDelta) and unparks owner:
    enqueue(appendSlot(4, 0, 2, { stateRef: 3 }));
    await flush();

    // `title` was overwritten by B's stateDelta ('new-B'), while inherited `count` and `meta` keep A's queued update!
    assert.deepEqual(hydratedState, { title: 'new-B', count: 1, meta: { rev: 1 } });
    assert.deepEqual(ownerPatches, [{ count: 2, meta: { rev: 2 } }]);

    enqueue(buildMarkerless(5, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('complete deferred checkpoint state preserves queued owner updates for unchanged primitive, object, and array keys', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('complete-unchanged-owner-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 2,
      state: { title: 'shell', count: 1, meta: { rev: 1 }, tags: ['a', 'b'], changedObj: { x: 1 } },
    });
    predefine('complete-unchanged-owner-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendSlot = (seq: number, kind: 0 | 1, boundaryId: number, state: Record<string, unknown>) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([seq, kind, boundaryId, currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, state })]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    enqueue(appendSlot(1, 1, 0, { title: 'init-A', count: 1, meta: { rev: 1 }, tags: ['a', 'b'], changedObj: { x: 1 }, unrelated: { big: [1, 2, 3] } }));
    await flush();
    enqueue(buildStateUpdate(2, 0, { title: 'updated-A', count: 2, meta: { rev: 2 }, tags: ['a', 'b', 'c'], changedObj: { x: 2 } }).sentinel);
    await flush();
    // Complete `state` re-emits unchanged `count`, `meta`, and `tags` (fresh JSON-parsed object/array identities)
    // alongside changed `title`, `changedObj`, and an unrelated `unrelated` object that must NOT be stringified:
    const seenStringify: unknown[] = [];
    const origStringify = JSON.stringify;
    const slotB = appendSlot(3, 0, 1, {
      title: 'new-B',
      count: 1,
      meta: { rev: 1 },
      tags: ['a', 'b'],
      changedObj: { x: 3 },
      unrelated: { big: [1, 2, 3, 4] },
    });
    JSON.stringify = ((value: unknown, ...rest: unknown[]) => {
      seenStringify.push(value);
      return origStringify(value, ...(rest as [never, never]));
    }) as typeof JSON.stringify;
    try {
      enqueue(slotB);
      await flush();
    } finally {
      JSON.stringify = origStringify;
    }

    assert.equal(
      seenStringify.some((v) => typeof v === 'object' && v !== null && 'big' in v),
      false,
      'unrelated checkpoint keys not in the queued mirror must not be stringified',
    );
    assert.deepEqual(hydratedState, {
      title: 'new-B',
      count: 1,
      meta: { rev: 1 },
      tags: ['a', 'b'],
      changedObj: { x: 3 },
      unrelated: { big: [1, 2, 3, 4] },
    });
    assert.deepEqual(ownerPatches, [{ count: 2, meta: { rev: 2 }, tags: ['a', 'b', 'c'] }]);

    enqueue(buildMarkerless(4, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  for (const encoding of ['stateRef', 'complete'] as const) {
    test(`interleaved unrelated boundary X gives identical owner reconciliation for ${encoding} B payload`, async () => {
      let hydratedState: Record<string, unknown> | undefined;
      const ownerPatches: Array<Record<string, unknown>> = [];
      const tag = `interleaved-x-${encoding.toLowerCase()}-page`;
      const page = element(tag, {
        hook(state) { hydratedState = state; },
        setState(p) { ownerPatches.push({ ...p }); },
      });
      const span = buildSpanCompletion(0, 0, page, {
        pendingDeferred: 2,
        state: { heading: 'Home', count: 0, keep: 1 },
      });
      predefine(tag);
      enqueue(span.sentinel);
      await flush();

      const pageChildren: FakeNode[] = [];
      const appendOwnerSlot = (
        seq: number,
        kind: 0 | 1,
        boundaryId: number,
        extra: Record<string, unknown>,
      ) => {
        const start = comment(`wb:${boundaryId}`);
        const end = comment(`/wb:${boundaryId}`);
        const script = element('script', {
          attrs: { 'data-webui-boundary': '' },
          text: JSON.stringify([
            seq,
            kind,
            boundaryId,
            currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, ...extra }),
          ]),
        });
        const sentinel = element('webui-hydrate');
        pageChildren.push(start, element('p'), end, script, sentinel);
        link(page, pageChildren);
        return sentinel;
      };

      // 1. Slot A commits as updatable with count: 1:
      enqueue(appendOwnerSlot(1, 1, 0, { stateRef: 0, stateDelta: { count: 1 } }));
      await flush();
      // 2. Host calls update(A, { count: 2, keep: 9 }) while owner is parked:
      enqueue(buildStateUpdate(2, 0, { count: 2, keep: 9 }).sentinel);
      await flush();
      // 3. Unrelated deferred boundary X outside this owner commits with count: 5:
      const xStart = comment('wb:2');
      const xEnd = comment('/wb:2');
      const xScript = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          3,
          1,
          2,
          currentCheckpointPayload({
            declarationId: 2,
            stateRef: 1,
            stateDelta: { count: 5 },
          }),
        ]),
      });
      const xSentinel = element('webui-hydrate');
      const xHost = element('main');
      link(xHost, [xStart, element('div'), xEnd, xScript, xSentinel]);
      enqueue(xSentinel);
      await flush();

      // 4. Slot B resolves with the same logical state `{ heading: 'Home', count: 5, keep: 1 }`,
      //    either via empty-delta `stateRef: 3` (resume_current) or complete `state`:
      enqueue(
        appendOwnerSlot(
          4,
          0,
          1,
          encoding === 'stateRef'
            ? { stateRef: 3 }
            : { state: { heading: 'Home', count: 5, keep: 1 } },
        ),
      );
      await flush();

      // Both encodings must hydrate with count: 5 and drop stale count: 2, while preserving unchanged keep: 9!
      assert.deepEqual(hydratedState, { heading: 'Home', count: 5, keep: 1 });
      assert.deepEqual(ownerPatches, [{ keep: 9 }]);

      enqueue(buildMarkerless(5, 1, {}).sentinel);
      await flush();
      assert.equal(__isHaltedForTests(), false);
    });
  }

  test('reconciles parked owner updates independently of object key order while preserving array order', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('key-order-reconcile-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 2,
      state: { meta: { a: 1, b: 2 }, list: [1, 2] },
    });
    predefine('key-order-reconcile-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendOwnerSlot = (
      seq: number,
      kind: 0 | 1,
      boundaryId: number,
      extra: Record<string, unknown>,
    ) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: JSON.stringify([
          seq,
          kind,
          boundaryId,
          currentCheckpointPayload({ declarationId: boundaryId, enclosingSpanInstanceId: 0, ...extra }),
        ]),
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Slot A commits as updatable with meta: { a: 1, b: 2 } and list: [1, 2]:
    enqueue(appendOwnerSlot(1, 1, 0, { state: { meta: { a: 1, b: 2 }, list: [1, 2] } }));
    await flush();
    // 2. Queued updates arrive for both `meta` and `list`:
    enqueue(buildStateUpdate(2, 0, { meta: { a: 9, b: 9 }, list: [9, 9] }).sentinel);
    await flush();
    // 3. Unrelated boundary X changes server state:
    const xStart = comment('wb:2');
    const xEnd = comment('/wb:2');
    const xScript = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        3,
        0,
        2,
        currentCheckpointPayload({ declarationId: 2, state: { meta: { a: 5, b: 5 }, list: [5, 5] } }),
      ]),
    });
    const xSentinel = element('webui-hydrate');
    link(element('main'), [xStart, element('div'), xEnd, xScript, xSentinel]);
    enqueue(xSentinel);
    await flush();
    // 4. Slot B restores logically identical `meta: { b: 2, a: 1 }` (different key order!)
    //    and reorders `list: [2, 1]` (different array order!):
    enqueue(appendOwnerSlot(4, 0, 1, { state: { meta: { b: 2, a: 1 }, list: [2, 1] } }));
    await flush();

    // `meta` keeps A's queued update (key order ignored); `list` drops A's queued update (array order preserved):
    assert.deepEqual(hydratedState, { meta: { b: 2, a: 1 }, list: [2, 1] });
    assert.deepEqual(ownerPatches, [{ meta: { a: 9, b: 9 } }]);

    enqueue(buildMarkerless(5, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('reconciles parked owner updates when a nested own __proto__ key changes in a later checkpoint', async () => {
    let hydratedState: Record<string, unknown> | undefined;
    const ownerPatches: Array<Record<string, unknown>> = [];
    const page = element('proto-key-reconcile-page', {
      hook(state) { hydratedState = state; },
      setState(p) { ownerPatches.push({ ...p }); },
    });
    const span = buildSpanCompletion(0, 0, page, {
      pendingDeferred: 2,
      state: { meta: JSON.parse('{"__proto__":{"label":"old"}}') },
    });
    predefine('proto-key-reconcile-page');
    enqueue(span.sentinel);
    await flush();

    const pageChildren: FakeNode[] = [];
    const appendOwnerSlot = (
      seq: number,
      kind: 0 | 1,
      boundaryId: number,
      rawStateJson: string,
    ) => {
      const start = comment(`wb:${boundaryId}`);
      const end = comment(`/wb:${boundaryId}`);
      const script = element('script', {
        attrs: { 'data-webui-boundary': '' },
        text: `[${seq},${kind},${boundaryId},{"componentStyles":{"version":1,"strategy":"style","resources":{},"closures":{}},"declarationId":${boundaryId},"enclosingSpanInstanceId":0,"state":${rawStateJson}}]`,
      });
      const sentinel = element('webui-hydrate');
      pageChildren.push(start, element('p'), end, script, sentinel);
      link(page, pageChildren);
      return sentinel;
    };

    // 1. Slot A commits as updatable with nested own `__proto__`:
    enqueue(appendOwnerSlot(1, 1, 0, '{"meta":{"__proto__":{"label":"old"}}}'));
    await flush();
    // 2. Queued update arrives for `meta`:
    enqueue(buildStateUpdate(2, 0, { meta: JSON.parse('{"__proto__":{"label":"queued"}}') }).sentinel);
    await flush();
    // 3. Slot B changes `meta` ONLY inside the nested own `__proto__` key:
    enqueue(appendOwnerSlot(3, 0, 1, '{"meta":{"__proto__":{"label":"new"}}}'));
    await flush();

    assert.equal(
      JSON.stringify(hydratedState),
      '{"meta":{"__proto__":{"label":"new"}}}',
    );
    assert.deepEqual(ownerPatches, [], 'stale queued meta patch must not replay over changed nested __proto__ value');

    enqueue(buildMarkerless(4, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('unparking a detached parked host abandons it and halts the stream fail-closed', async () => {
    performance.clearMarks();
    let ownerHydrated = false;
    let ownerAbandoned = false;
    const page = element('detached-unpark-page', {
      hook() { ownerHydrated = true; },
      abandon() { ownerAbandoned = true; },
    });
    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 1, state: { heading: 'Home' } });
    predefine('detached-unpark-page');
    enqueue(span.sentinel);
    await flush();

    // Inner widget inside the final deferred slot detaches the parked host during activation:
    const widget = element('detaching-slot-widget', {
      hook(_s, bypass) {
        if (bypass !== page) return ACTIVATION_ANCESTOR_BARRIER;
        page.remove();
        return ACTIVATION_ACTIVATED;
      },
    });
    widget.setAttribute('data-ws', '');
    widget.setAttribute('data-ws-enclosing', '0');
    predefine('detaching-slot-widget');

    const start = comment('wb:0');
    const end = comment('/wb:0');
    const script = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([
        1,
        0,
        0,
        currentCheckpointPayload({ declarationId: 0, enclosingSpanInstanceId: 0, state: { label: 'A' } }),
      ]),
    });
    const sentinel = element('webui-hydrate');
    link(page, [start, widget, end, script, sentinel]);

    enqueue(sentinel);
    await flush();

    assert.equal(ownerHydrated, false);
    assert.equal(ownerAbandoned, true);
    assert.equal(__isHaltedForTests(), true);
    assert.equal(performance.getEntriesByName('webui:span:0').length, 0);

    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('late-defined unparked owner keeps deferred boundary updates owner-only without subscribing unrelated children', async () => {
    const ownerPatches: Array<Record<string, unknown>> = [];
    const childPatches: Array<Record<string, unknown>> = [];
    let childHydrated = false;
    const outsideChild = element('outside-header-child', {
      hook() { childHydrated = true; },
      setState(p) { childPatches.push({ ...p }); },
    });
    outsideChild.setAttribute('data-ws', '');
    const page = element('owner-only-late-page', { hook() {} });
    const span = buildSpanCompletion(0, 0, page, { pendingDeferred: 1, state: { heading: 'Home' } });
    link(page, [outsideChild]);
    predefine('outside-header-child');
    enqueue(span.sentinel);
    await flush();

    // Commit updatable deferred boundary (id=0) while owner is undefined:
    const start = comment('wb:0');
    const end = comment('/wb:0');
    const script = element('script', {
      attrs: { 'data-webui-boundary': '' },
      text: JSON.stringify([1, 1, 0, currentCheckpointPayload({ declarationId: 0, enclosingSpanInstanceId: 0, state: { note: 'v1' } })]),
    });
    const sentinel = element('webui-hydrate');
    link(page, [outsideChild, start, element('p'), end, script, sentinel]);
    enqueue(sentinel);
    await flush();

    enqueue(buildStateUpdate(2, 0, { note: 'v2' }).sentinel);
    await flush();

    // Define owner: owner gets `note: 'v2'`, outsideChild hydrates cleanly but receives ZERO boundary updates!
    (page as unknown as { setState: (p: Record<string, unknown>) => void }).setState = (p) => ownerPatches.push({ ...p });
    defineTag('owner-only-late-page');
    await flush();

    assert.equal(childHydrated, true);
    assert.deepEqual(ownerPatches, [{ note: 'v2' }]);
    assert.deepEqual(childPatches, []);

    enqueue(buildStateUpdate(3, 0, { note: 'v3' }).sentinel);
    await flush();
    assert.deepEqual(ownerPatches, [{ note: 'v2' }, { note: 'v3' }]);
    assert.deepEqual(childPatches, []);

    enqueue(buildMarkerless(4, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('a nested island is activated exactly once in a single walk', async () => {
    const activated: string[] = [];
    const inner = element('my-inner', { hook() { activated.push('my-inner'); } });
    const outer = element('my-outer', {
      hook() {
        activated.push('my-outer');
      },
      children: [inner],
    });
    const b = buildBoundary(0, 0, [outer], { state: {} });

    predefine('my-outer', 'my-inner');
    enqueue(b.sentinel);
    await flush();

    assert.deepEqual(activated, ['my-outer', 'my-inner']);
    assert.equal(activated.length, 2, 'each nested root activated exactly once');
  });

  test('nested islands inside an open declarative shadow root activate exactly once', async () => {
    const activated: string[] = [];
    const inner = element('my-shadow-inner', { hook() { activated.push('my-shadow-inner'); } });
    const outer = element('my-shadow-outer', {
      hook() {
        activated.push('my-shadow-outer');
      },
      shadowChildren: [inner],
    });
    const b = buildBoundary(0, 0, [outer], { state: {} });

    predefine('my-shadow-outer', 'my-shadow-inner');
    enqueue(b.sentinel);
    await flush();

    assert.deepEqual(activated, ['my-shadow-outer', 'my-shadow-inner']);
    assert.equal(hasWs(outer), false);
    assert.equal(hasWs(inner), false);
  });

  test('an undefined outer blocks its defined child while siblings continue', async () => {
    const activated: string[] = [];
    const child = element('my-barrier-child', { hook() { activated.push('child'); } });
    const outer = element('my-barrier-outer', {
      hook() { activated.push('outer'); },
      children: [child],
    });
    const sibling = element('my-barrier-sibling', { hook() { activated.push('sibling'); } });
    const b = buildBoundary(0, 0, [outer, sibling], { state: {} });

    predefine('my-barrier-child', 'my-barrier-sibling');
    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    assert.deepEqual(activated, ['sibling']);
    assert.equal(whenDefinedCalls.get('my-barrier-outer'), 1);
    assert.equal(whenDefinedCalls.get('my-barrier-child'), undefined);

    defineTag('my-barrier-outer');
    await flush();

    assert.deepEqual(activated, ['sibling', 'outer', 'child']);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('an undefined child gets no waiter until its undefined outer activates', async () => {
    const activated: string[] = [];
    const child = element('my-late-child', { hook() { activated.push('child'); } });
    const outer = element('my-late-outer', {
      hook() { activated.push('outer'); },
      children: [child],
    });
    const b = buildBoundary(0, 0, [outer], { state: {} });

    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    assert.deepEqual(activated, []);
    assert.equal(whenDefinedCalls.get('my-late-outer'), 1);
    assert.equal(whenDefinedCalls.get('my-late-child'), undefined);

    defineTag('my-late-outer');
    await flush();
    assert.deepEqual(activated, ['outer']);
    assert.equal(whenDefinedCalls.get('my-late-child'), 1);

    defineTag('my-late-child');
    await flush();
    assert.deepEqual(activated, ['outer', 'child']);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('an undefined shadow host retains its shadow child behind the barrier', async () => {
    const activated: string[] = [];
    const child = element('my-late-shadow-child', { hook() { activated.push('child'); } });
    const outer = element('my-late-shadow-outer', {
      hook() { activated.push('outer'); },
      shadowChildren: [child],
    });
    const b = buildBoundary(0, 0, [outer], { state: {} });

    predefine('my-late-shadow-child');
    enqueue(b.sentinel);
    await flush();
    assert.deepEqual(activated, []);

    defineTag('my-late-shadow-outer');
    await flush();
    assert.deepEqual(activated, ['outer', 'child']);
  });

  test('an unmarked third-party custom element is ignored by streaming activation', async () => {
    const activated: string[] = [];
    const thirdParty = element('lazy-icon');
    const webuiRoot = element('my-owned', {
      hook() {
        activated.push('my-owned');
      },
      children: [thirdParty],
    });
    const b = buildBoundary(0, 0, [webuiRoot], { state: {} });

    predefine('my-owned');
    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    assert.deepEqual(activated, ['my-owned']);
    assert.equal(whenDefinedCalls.get('lazy-icon'), undefined, 'unmarked descendants create no waiter');
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('undefined tags register one waiter per unique tag and activate on define', async () => {
    const activated: string[] = [];
    // Two instances of the same not-yet-defined tag.
    const a = element('my-late', { hook() { activated.push('a'); } });
    const c = element('my-late', { hook() { activated.push('c'); } });
    const b = buildBoundary(0, 0, [a, c], { state: {} });
    const fields = Reflect.ownKeys(a);

    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    assert.deepEqual(activated, [], 'undefined tag is not activated until its class defines');
    assert.equal(whenDefinedCalls.get('my-late'), 1, 'exactly one waiter for the unique undefined tag');
    // The terminal boundary committed, but the late activation holds the gate
    // open, so hydration is not yet complete.
    let lc = __getLifecycleStateForTests();
    assert.equal(lc.completed, false, 'completion is gated on the late activation');
    assert.equal(lc.pendingLateActivations, 1, 'one late-activation wait outstanding');
    assert.equal(__pendingTagWaiterCountForTests(), 1, 'one tag waiter outstanding');
    assert.deepEqual(Reflect.ownKeys(a), fields, 'pending state never changes the root object shape');

    defineTag('my-late');
    await flush();
    assert.deepEqual(activated, ['a', 'c'], 'both deferred instances activate once defined');
    lc = __getLifecycleStateForTests();
    assert.equal(lc.pendingLateActivations, 0, 'late-activation settled exactly once');
    assert.equal(__pendingTagWaiterCountForTests(), 0, 'waiter cleared');
    assert.equal(lc.completed, true, 'hydration completes once the late activation resolves');
    assert.equal(hasPending(a), false, 'stashed state consumed');
    assert.equal(hasPending(c), false, 'stashed state consumed');
    assert.deepEqual(Reflect.ownKeys(a), fields, 'late activation adds or deletes no temporary root fields');
  });

  test('one tag waiter activates more than 10k exact roots across boundaries', async () => {
    let activated = 0;
    const activate = () => { activated++; };
    const firstRoots: FakeElement[] = [];
    const secondRoots: FakeElement[] = [];
    for (let i = 0; i < 6_000; i++) {
      firstRoots.push(element('my-many', { hook: activate }));
      secondRoots.push(element('my-many', { hook: activate }));
    }

    const first = buildBoundary(0, 0, firstRoots, { state: { boundary: 0 } });
    enqueue(first.sentinel);
    await flush();
    const second = buildBoundary(1, 0, secondRoots, { state: { boundary: 1 } });
    enqueue(second.sentinel);
    await flush();
    const terminal = buildMarkerless(2, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    assert.equal(whenDefinedCalls.get('my-many'), 1, 'one native promise is shared by the tag');
    assert.equal(__pendingUndefinedRootCountForTests(), 12_000, 'all exact roots remain tracked');

    defineTag('my-many');
    await flush();

    assert.equal(activated, 12_000, 'the waiter has no one-shot 10k truncation');
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('definition upgrades and activates an exact root that remains detached', async () => {
    let received: Record<string, unknown> | undefined;
    const late = element('my-detached', { attrs: { 'data-ws': '' } });
    const b = buildBoundary(0, 0, [late], { state: { exact: true } });
    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    detach(late);

    defineTag('my-detached', true, (state) => {
      received = state;
    });
    await flush();

    assert.equal(late.isConnected, false, 'the root remains detached throughout definition');
    assert.equal(upgradeCalls.get('my-detached'), 1, 'the detached exact root is explicitly upgraded');
    assert.deepEqual(received, { exact: true }, 'the installed hook receives the stashed state');
    assert.equal(hasPending(late), false);
    assert.equal(hasWs(late), false);
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('a detached root reattached before whenDefined reacts resumes synchronously', async () => {
    const late = element('my-reattach', { attrs: { 'data-ws': '' } });
    const b = buildBoundary(0, 0, [late], { state: { resumed: true } });
    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    detach(late);

    let received: Record<string, unknown> | undefined;
    defineTag('my-reattach', true, (state) => {
      received = state;
    });
    // Definition queues the whenDefined reaction. Reattachment can upgrade and
    // connect the element synchronously before that reaction gets its turn.
    const reattachedBody = body();
    link(reattachedBody, [late]);
    customElements.upgrade(late as unknown as Element);
    assert.equal(typeof resumeStreamingRoot, 'function', 'one shared reconnect seam is installed');
    assert.equal(resumeStreamingRoot!(late as unknown as Element), true);
    await flush();

    assert.deepEqual(received, { resumed: true });
    assert.equal(hasPending(late), false);
    assert.equal(hasWs(late), false);
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(__getLifecycleStateForTests().completed, true);
    assert.equal(upgradeCalls.get('my-reattach'), 1, 'the whenDefined reaction does not upgrade it again');
  });

  test('a detached root whose defined class cannot resume is cleaned as a stream failure', async () => {
    const late = element('my-no-resume', { attrs: { 'data-ws': '' } });
    const b = buildBoundary(0, 0, [late], { state: { abandoned: true } });
    enqueue(b.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();
    detach(late);

    const previousError = console.error;
    console.error = () => {};
    try {
      defineTag('my-no-resume', false);
      await flush();
    } finally {
      console.error = previousError;
    }

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true);
    assert.equal(lc.streamingGateAborted, true);
    assert.equal(lc.completed, false);
    assert.equal(lc.pendingLateActivations, 0);
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(hasPending(late), false);
    assert.equal(hasWs(late), false);
    assert.equal(upgradeCalls.get('my-no-resume'), 1);
  });

  test('a halted stream removes a sentinel that arrives afterward', async () => {
    // Force halt via a missing payload script.
    const orphan = element('webui-hydrate');
    const root = body();
    link(root, [orphan]);
    enqueue(orphan);
    await flush();
    assert.equal(__isHaltedForTests(), true);

    const late = element('webui-hydrate');
    const root2 = body();
    link(root2, [late]);
    enqueue(late);
    await flush();
    assert.equal(late.parentNode, null, 'sentinel dropped and removed after halt');

    // A full boundary arriving after the halt has its adjacent payload/markers
    // cleaned too — not just the bare sentinel — while its root survives.
    const post = buildBoundary(1, 0, [element('my-post', { hook() {} })], { state: {} });
    enqueue(post.sentinel);
    await flush();
    assertScaffoldCleaned(post);
  });

  test('fail() abandons undefined-tag waiters without double-settling on later define', async () => {
    // A committed non-terminal boundary with an undefined tag, then a halt
    // from a malformed follow-up. The undefined tag must be abandoned: its
    // stashed state cleared, its late-activation settled exactly once, and a
    // later class definition must neither activate nor underflow the count.
    const activated: string[] = [];
    const late = element('my-abandon', { hook() { activated.push('x'); } });
    const b0 = buildBoundary(0, 0, [late], { state: {} });
    enqueue(b0.sentinel);
    await flush();
    assert.equal(__pendingTagWaiterCountForTests(), 1, 'one waiter registered');
    assert.equal(__getLifecycleStateForTests().pendingLateActivations, 1);

    // Halt via a malformed boundary at the next sequence.
    const bad = buildRawBoundary(1, '[1,0,{', []);
    enqueue(bad.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true);

    // Abandonment balanced the lifecycle exactly once and cleared bookkeeping.
    const lc = __getLifecycleStateForTests();
    assert.equal(__pendingTagWaiterCountForTests(), 0, 'waiter set cleared on fail');
    assert.equal(lc.pendingLateActivations, 0, 'late-activation settled once on fail');
    assert.equal(hasPending(late), false, 'stashed state cleared on fail');

    // The uncancellable whenDefined promise resolves later: must not activate
    // the abandoned root nor underflow the settled count.
    defineTag('my-abandon');
    await flush();
    assert.deepEqual(activated, [], 'abandoned root is never activated');
    assert.equal(__getLifecycleStateForTests().pendingLateActivations, 0, 'no underflow after late define');
    assert.equal(__pendingTagWaiterCountForTests(), 0);
  });

  test('failure abandons a detached undefined outer and its retained child', async () => {
    let outerAbandoned = 0;
    let childAbandoned = 0;
    const child = element('my-retained-child', {
      hook() {},
      abandon() { childAbandoned++; },
    });
    const outer = element('my-retained-outer', {
      hook() {},
      abandon() { outerAbandoned++; },
      children: [child],
    });
    const b = buildBoundary(0, 0, [outer], { state: {} });
    enqueue(b.sentinel);
    await flush();
    detach(outer);

    const bad = buildRawBoundary(1, '[1,0,{', []);
    enqueue(bad.sentinel);
    await flush();

    assert.equal(outerAbandoned, 1);
    assert.equal(childAbandoned, 1);
    assert.equal(hasWs(outer), false);
    assert.equal(hasWs(child), false);
  });

  test('a terminal record with an unexpected payload still completes', async () => {
    // The terminal path reads no payload fields, so an unrecognized one is
    // ignored rather than halting a page that has already rendered and
    // hydrated. Incompatible terminal semantics must bump the envelope
    // version instead of relying on a per-field check here.
    const b = buildMarkerless(0, 1, { boom: 1 });
    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), false, 'an unknown terminal field is tolerated');
    const lc = __getLifecycleStateForTests();
    assert.equal(lc.terminalReached, true, 'terminal is reached');
    assert.equal(lc.completed, true, 'hydration still completes');
    assert.equal(lc.pendingBoundaries, 0, 'the pending boundary still settles');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), true);
    assert.equal(b.sentinel.parentNode, null, 'sentinel removed');
    assert.equal(b.scriptEl.parentNode, null, 'payload script removed');
  });

  test('a successful terminal commit dispatches hydration-complete', async () => {
    const b = buildMarkerless(0, 1, {});
    enqueue(b.sentinel);
    await flush();

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(lc.terminalReached, true, 'terminal marked reached on success');
    assert.equal(lc.completed, true, 'hydration completes');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), true);
  });

  test('queue overflow cleans the overflowing boundary and halts', async () => {
    // Saturate the queue without draining, then push one more real boundary:
    // the overflowing boundary's scaffold must be cleaned synchronously.
    const MAX = 512;
    for (let i = 0; i < MAX; i++) {
      const filler = element('webui-hydrate');
      const root = body();
      link(root, [filler]);
      // Enqueue directly without flushing so the queue never drains.
      __enqueueSentinelForTests(filler as unknown as Element);
    }
    const overflow = buildBoundary(0, 0, [element('my-overflow', { hook() {} })], { state: {} });
    __enqueueSentinelForTests(overflow.sentinel as unknown as Element);

    assert.equal(__isHaltedForTests(), true, 'overflow halts the coordinator');
    assertScaffoldCleaned(overflow);
  });

  test('paused fallback replay admits 512 checkpoints plus terminal incrementally within the unread-queue bound', async () => {
    const hydrated: number[] = [];
    predefine('replay-cell');

    configureDpuFallback(null, true);
    // Terminal arrives first while fallback import is pending.
    enqueue(buildMarkerless(512, 1, {}).sentinel);
    // Fallback connects all 512 buffered checkpoints in reverse order before unpausing.
    for (let i = 511; i >= 0; i--) {
      const cell = element('replay-cell', { hook() { hydrated.push(i); } });
      enqueue(buildBoundary(i, 0, [cell], { state: { i } }).sentinel);
    }

    configureDpuFallback(null, false);
    await flush();

    assert.equal(__isHaltedForTests(), false, '512 deferred checkpoints + terminal must not overflow unread queue');
    assert.equal(hydrated.length, 512);
    assert.equal(hydrated[0], 0);
    assert.equal(hydrated[511], 511);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('latched DOMContentLoaded waits for sliced fallback replay drain before checking truncation', async () => {
    const win = window as unknown as { __WEBUI_STREAMING_SLICE_MS__?: number };
    const savedSlice = win.__WEBUI_STREAMING_SLICE_MS__;
    const savedReadyState = (document as unknown as { readyState?: string }).readyState;
    const { messages, restore } = captureErrors();
    try {
      // 1) Valid stream: DOMContentLoaded fires while paused, sliced drain yields between checkpoints.
      win.__WEBUI_STREAMING_SLICE_MS__ = 0.0001;
      (document as unknown as { readyState: string }).readyState = 'complete';
      predefine('slice-cell');
      const seen: number[] = [];

      configureDpuFallback(null, true);
      __installTruncationGuardForTests();
      await flush();

      enqueue(buildMarkerless(3, 1, {}).sentinel);
      for (let i = 0; i < 3; i++) {
        const cell = element('slice-cell', {
          hook() {
            // Busy-wait ~1ms so sliced drain yields between checkpoints.
            const t0 = performance.now();
            while (performance.now() - t0 < 1) { /* spin */ }
            seen.push(i);
          },
        });
        enqueue(buildBoundary(i, 0, [cell], { state: {} }).sentinel);
      }

      configureDpuFallback(null, false);
      const deadline = Date.now() + 2000;
      while (
        !__getLifecycleStateForTests().completed &&
        !__isHaltedForTests() &&
        Date.now() < deadline
      ) {
        await new Promise((r) => setTimeout(r, 10));
      }
      await flush();

      assert.equal(__isHaltedForTests(), false, `sliced replay must not falsely truncate: ${messages.join('; ')}`);
      assert.deepEqual(seen, [0, 1, 2]);
      assert.equal(__getLifecycleStateForTests().completed, true);

      // 2) Truncated stream with 0 buffered records still fails once unpaused.
      __resetStreamingCoordinatorForTests();
      configureDpuFallback(null, true);
      __installTruncationGuardForTests();
      await flush();
      assert.equal(__isHaltedForTests(), false, 'must stay paused while fallback loads');
      configureDpuFallback(null, false);
      await flush();
      assert.equal(__isHaltedForTests(), true, 'empty truncated stream must fail after unpause');
      assertLogged(messages, 'truncated stream before terminal');
    } finally {
      restore();
      win.__WEBUI_STREAMING_SLICE_MS__ = savedSlice;
      if (savedReadyState !== undefined) {
        (document as unknown as { readyState: string }).readyState = savedReadyState;
      }
    }
  });

  test('halt cancels pending fallback without flushing and disconnects late fallback registration', async () => {
    const { messages, restore } = captureErrors();
    try {
      const calls: Array<boolean | undefined> = [];
      configureDpuFallback([(flushFlag) => calls.push(flushFlag)], true);
      // Overflow the paused replay buffer (MAX_REPLAY_RECORDS = 4096) to trigger a halt.
      for (let i = 0; i < 4097; i++) {
        enqueue(buildStateUpdate(i, 0, { n: i }).sentinel);
      }
      assert.equal(__isHaltedForTests(), true);
      assert.deepEqual(calls, [undefined], 'halt must cancel fallback without forcing open-template flush');
      assertLogged(messages, 'queued boundaries exceed 4096');

      // A late fallback registration after halt must disconnect immediately instead of installing.
      let lateDisconnected = 0;
      let lateFlushed = 0;
      configureDpuFallback([() => { lateDisconnected++; }, () => { lateFlushed++; }], false);
      assert.equal(lateDisconnected, 1);
      assert.equal(lateFlushed, 0);

      // Contrast: normal terminal completion passes flush=true so trailing open templates settle.
      __resetStreamingCoordinatorForTests();
      const terminalCalls: Array<boolean | undefined> = [];
      configureDpuFallback([(flushFlag) => terminalCalls.push(flushFlag), () => {}], false);
      enqueue(buildMarkerless(0, 1, {}).sentinel);
      await flush();
      assert.equal(__isHaltedForTests(), false);
      assert.deepEqual(terminalCalls, [true]);
    } finally {
      restore();
    }
  });

  test('drains gap-free updates for committed updatable boundaries while fallback is paused without completing early', async () => {
    let lastCount = -1;
    let updateCalls = 0;
    const ticker = element('live-ticker', {
      hook() {},
      setState(state) {
        updateCalls++;
        lastCount = state.count as number;
      },
    });
    predefine('live-ticker');

    // Commit boundary 0 as Updatable (seq 0).
    enqueue(buildUpdatableBoundary(0, 0, [ticker], { state: { count: 0 } }).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);

    // Pause for a scriptless deferred Final patch (emits no numbered record).
    configureDpuFallback([() => {}], true);

    // Stream 4,200 gap-free updates across parser turns (> MAX_REPLAY_RECORDS = 4,096).
    const total = 4200;
    for (let batch = 0; batch < total; batch += 64) {
      const end = Math.min(batch + 64, total);
      for (let i = batch; i < end; i++) {
        enqueue(buildStateUpdate(i + 1, 0, { count: i + 1 }).sentinel);
      }
      await flush();
    }
    assert.equal(__isHaltedForTests(), false, 'sustained gap-free updates must not hit replay cap');
    assert.equal(updateCalls, total);
    assert.equal(lastCount, total);

    // An update with a sequence gap (missing checkpoint seq total+1) MUST stay buffered until unpause.
    const latePanel = element('late-panel', { hook() {} });
    predefine('late-panel');
    enqueue(buildStateUpdate(total + 2, 0, { count: total + 2 }).sentinel);
    await flush();
    assert.equal(lastCount, total, 'gapped update must wait for missing checkpoint');

    // Terminal MUST also wait until fallback finishes adopting outstanding patches and unpauses.
    enqueue(buildMarkerless(total + 3, 1, {}).sentinel);
    await flush();
    assert.equal(__getLifecycleStateForTests().completed, false, 'terminal must wait while paused');

    // Fallback adopts the missing checkpoint (seq total+1, boundaryId 1) and unpauses.
    enqueue(buildUpdatableBoundary(total + 1, 1, [latePanel], { state: {} }).sentinel);
    configureDpuFallback(null, false);
    await flush();

    assert.equal(__isHaltedForTests(), false);
    assert.equal(lastCount, total + 2);
    assert.equal(__getLifecycleStateForTests().completed, true);

    // Gap-free terminal right after a scriptless deferred patch must ALSO wait until unpause.
    __resetStreamingCoordinatorForTests();
    __resetLifecycleForTests();
    beginStreamingGate();
    let count2 = 0;
    const ticker2 = element('live-ticker-2', {
      hook() {},
      setState(state) {
        count2 = state.count as number;
      },
    });
    predefine('live-ticker-2');
    enqueue(buildUpdatableBoundary(0, 0, [ticker2], { state: { count: 0 } }).sentinel);
    await flush();
    configureDpuFallback([() => {}], true);
    enqueue(buildStateUpdate(1, 0, { count: 7 }).sentinel);
    enqueue(buildMarkerless(2, 1, {}).sentinel);
    await flush();
    assert.equal(count2, 7, 'gap-free update ahead of terminal drains immediately');
    assert.equal(__getLifecycleStateForTests().completed, false, 'gap-free terminal must still wait for unpause');
    configureDpuFallback(null, false);
    await flush();
    assert.equal(__isHaltedForTests(), false);
    assert.equal(__getLifecycleStateForTests().completed, true);
  });

  test('does not re-decode a blocked paused head on subsequent parser turns and clears blocked state on unpause, halt, and reset', async () => {
    const origParse = JSON.parse;
    let parseCalls = 0;
    const parseSpy: typeof JSON.parse = function (text, reviver) {
      parseCalls++;
      return origParse.call(JSON, text, reviver);
    };

    const counts: number[] = [];
    const ticker = element('blocked-ticker', {
      hook() {},
      setState(state) {
        counts.push(state.count as number);
      },
    });
    const latePanel = element('blocked-late', { hook() {} });
    predefine('blocked-ticker', 'blocked-late');

    try {
      // Commit boundary 0 as Updatable (seq 0) and pause while fallback loads.
      enqueue(buildUpdatableBoundary(0, 0, [ticker], { state: { count: 0 } }).sentinel);
      await flush();
      configureDpuFallback([() => {}], true);

      JSON.parse = parseSpy;

      // One gap-free update (seq 1) still drains normally.
      enqueue(buildStateUpdate(1, 0, { count: 1 }).sentinel);
      await flush();
      assert.deepEqual(counts, [1]);
      assert.equal(parseCalls, 1);

      // First gapped update (seq 3, behind unadopted checkpoint seq 2) is decoded once, then blocks.
      enqueue(buildStateUpdate(3, 0, { count: 3 }).sentinel);
      await flush();
      assert.deepEqual(counts, [1]);
      assert.equal(parseCalls, 2);

      // 15 subsequent parser turns (including re-registering disconnect via configureDpuFallback(..., true))
      // must perform ZERO additional JSON.parse calls on the blocked head.
      for (let seq = 4; seq < 19; seq++) {
        enqueue(buildStateUpdate(seq, 0, { count: seq }).sentinel);
        await flush();
      }
      configureDpuFallback([() => {}], true);
      enqueue(buildUpdatableBoundary(2, 1, [latePanel], { state: {} }).sentinel);
      await flush();
      assert.equal(parseCalls, 2, 'blocked head must not be re-decoded on later parser turns');

      // Unpausing reorders and drains seq 2..18 cleanly.
      configureDpuFallback(null, false);
      enqueue(buildMarkerless(19, 1, {}).sentinel);
      await flush();
      assert.equal(__isHaltedForTests(), false);
      assert.equal(counts.length, 17);
      assert.equal(counts[counts.length - 1], 18);
      assert.equal(__getLifecycleStateForTests().completed, true);

      // Blocked state must also clear on halt + reset so a new paused session drains gap-free updates.
      JSON.parse = origParse;
      __resetStreamingCoordinatorForTests();
      __resetLifecycleForTests();
      beginStreamingGate();
      const { restore } = captureErrors();
      try {
        let countAfterReset = 0;
        const t2 = element('blocked-ticker-2', {
          hook() {},
          setState(state) {
            countAfterReset = state.count as number;
          },
        });
        predefine('blocked-ticker-2');
        enqueue(buildUpdatableBoundary(0, 0, [t2], { state: { count: 0 } }).sentinel);
        await flush();
        configureDpuFallback([() => {}], true);
        // Trigger blocked state (seq 2 ahead of seq 1), then overflow replay to halt.
        enqueue(buildStateUpdate(2, 0, { count: 2 }).sentinel);
        await flush();
        for (let i = 0; i < 4096; i++) {
          enqueue(buildStateUpdate(i + 3, 0, { count: i + 3 }).sentinel);
        }
        assert.equal(__isHaltedForTests(), true);

        // Reset and verify gap-free paused updates drain immediately (not stuck blocked).
        __resetStreamingCoordinatorForTests();
        __resetLifecycleForTests();
        beginStreamingGate();
        enqueue(buildUpdatableBoundary(0, 0, [t2], { state: { count: 0 } }).sentinel);
        await flush();
        configureDpuFallback([() => {}], true);
        enqueue(buildStateUpdate(1, 0, { count: 99 }).sentinel);
        await flush();
        assert.equal(countAfterReset, 99);
      } finally {
        restore();
      }
    } finally {
      JSON.parse = origParse;
    }
  });

  test('successful state updates avoid diagnostic tagName reads until a root fails', async () => {
    const { applyStateUpdate } = await import('./streaming-state.js');
    let tagReads = 0;
    const received: Record<string, unknown>[] = [];
    const okRoot = {
      get tagName() {
        tagReads++;
        return 'LIVE-CARD';
      },
      setState(patch: Record<string, unknown>) {
        received.push(patch);
      },
    } as unknown as Element;

    assert.equal(applyStateUpdate(okRoot, { count: 1 }), null);
    assert.deepEqual(received, [{ count: 1 }]);
    assert.equal(tagReads, 0, 'successful update must not read or lowercase tagName');

    const missingSetter = {
      get tagName() {
        tagReads++;
        return 'NO-SETTER';
      },
    } as unknown as Element;
    assert.equal(applyStateUpdate(missingSetter, { count: 2 }), '<no-setter> lacks setState()');
    assert.equal(tagReads, 1);

    const { messages, restore } = captureErrors();
    try {
      const throwingRoot = {
        get tagName() {
          tagReads++;
          return 'BAD-CARD';
        },
        setState() {
          throw new Error('boom');
        },
      } as unknown as Element;
      assert.equal(applyStateUpdate(throwingRoot, { count: 3 }), null);
      assert.equal(tagReads, 2);
      assertLogged(messages, 'state update failed for <bad-card>: boom');
    } finally {
      restore();
    }
  });

  test('an element-cap breach aborts instead of partially committing', async () => {
    const roots: FakeElement[] = [];
    for (let i = 0; i < 10_001; i++) {
      roots.push(element('my-capped', { attrs: { 'data-ws': '' }, hook() {} }));
    }
    const b = buildBoundary(0, 0, roots, { state: {} });
    (window as unknown as { __WEBUI_STREAMING_DEBUG__: boolean }).__WEBUI_STREAMING_DEBUG__ = true;
    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true, 'the cap is a stream failure');
    assertScaffoldCleaned(b);
    assert.equal(hasPending(roots[0]), false, 'stashed state from the partial walk is released');
    assert.equal(hasWs(roots[10_000]), false, 'the first unactivated root is cleaned in the forward pass');
    assert.equal(__pendingTagWaiterCountForTests(), 0);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(boundaryEvents().length, 0, 'a failed boundary emits no success event');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
    assert.equal(lc.streamingGateAborted, true);
    assert.equal(lc.terminalReached, false);
    assert.equal(lc.pendingBoundaries, 0, 'boundary accounting remains balanced');
    assert.equal(lc.pendingLateActivations, 0, 'partial late-activation accounting is balanced');
  });

  test('a marker-scan breach aborts and bounded forward cleanup reaches remaining roots', async () => {
    const children: FakeNode[] = [];
    for (let i = 0; i < 50_001; i++) children.push(comment('padding'));
    let activated = false;
    const late = element('my-after-scan-cap', {
      attrs: { 'data-ws': '' },
      hook() {
        activated = true;
      },
    });
    children.push(late);
    const wrapper = element('div', { children });
    const b = buildBoundary(0, 0, [wrapper], { state: {} });
    predefine('my-after-scan-cap');
    (window as unknown as { __WEBUI_STREAMING_DEBUG__: boolean }).__WEBUI_STREAMING_DEBUG__ = true;
    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    assert.equal(__isHaltedForTests(), true);
    assert.equal(activated, false, 'nodes after the scan cap are never activated');
    assert.equal(hasWs(late), false, 'bounded forward cleanup strips a remaining streamed marker');
    assertScaffoldCleaned(b);
    assert.equal(boundaryEvents().length, 0);
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
    assert.equal(__getLifecycleStateForTests().pendingBoundaries, 0);
  });

  test('__resetStreamingCoordinatorForTests balances lifecycle without underflow', async () => {
    // Leave a live waiter, then reset: abandonment must settle the count to
    // exactly zero (never negative), and a stale later define must no-op.
    const activated: string[] = [];
    const late = element('my-reset', { hook() { activated.push('x'); } });
    const b = buildBoundary(0, 0, [late], { state: {} });
    enqueue(b.sentinel);
    await flush();
    assert.equal(__pendingTagWaiterCountForTests(), 1);
    assert.equal(__getLifecycleStateForTests().pendingLateActivations, 1);

    __resetStreamingCoordinatorForTests();
    // Reset settles the abandoned waiter; lifecycle count is cleared by the
    // companion lifecycle reset. Waiter set is empty.
    assert.equal(__pendingTagWaiterCountForTests(), 0, 'waiters cleared on reset');
    __resetLifecycleForTests();

    // A stale whenDefined resolution from before the reset must not mutate the
    // fresh generation's state.
    defineTag('my-reset');
    await flush();
    assert.deepEqual(activated, [], 'stale resolution does not activate after reset');
    const lc = __getLifecycleStateForTests();
    assert.equal(lc.pendingLateActivations, 0, 'no underflow from a stale resolution');
    assert.ok(lc.pendingLateActivations >= 0, 'late-activation count never negative');
  });

  test('an illegal record queued behind terminal aborts before hydration-complete', async () => {
    const terminal = buildMarkerless(0, 1, {});
    const post = buildRawBoundary(1, '[1,0,{}]', []);

    // Both records are present before the single pump runs. The terminal must
    // remain tentative until the queue validates the record behind it.
    enqueue(terminal.sentinel);
    enqueue(post.sentinel);
    await flush();

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true);
    assertScaffoldCleaned(post);
    assert.equal(lc.streamingGateAborted, true);
    assert.equal(lc.completed, false, 'terminal cannot complete before the queued tail is rejected');
    assert.equal(lc.pendingBoundaries, 0, 'the tentative terminal boundary settles on abort');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
  });

  test('a record after a committed terminal is rejected and never completes, even with an open waiter', async () => {
    // A non-terminal boundary opens an undefined-tag waiter. The following
    // canonical empty terminal commits, so completion is gated on activation.
    const activated: string[] = [];
    const open = element('my-open', { hook() { activated.push('x'); } });
    const openBoundary = buildBoundary(0, 0, [open], { state: {} });
    enqueue(openBoundary.sentinel);
    await flush();
    const terminal = buildMarkerless(1, 1, {});
    enqueue(terminal.sentinel);
    await flush();

    let lc = __getLifecycleStateForTests();
    assert.equal(lc.terminalReached, true, 'terminal committed');
    assert.equal(lc.completed, false, 'completion gated on the open late activation');
    assert.equal(__pendingTagWaiterCountForTests(), 1);

    // A malformed record arrives after the terminal: it must be rejected (its
    // scaffold cleaned + stream halted/aborted), and settling the abandoned
    // waiter during failure must NOT dispatch hydration-complete.
    const post = buildRawBoundary(2, '[bad', []);
    enqueue(post.sentinel);
    await flush();

    assertScaffoldCleaned(post);
    lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true, 'post-terminal record halts');
    assert.equal(lc.streamingGateAborted, true, 'the gate is aborted on failure');
    assert.equal(__pendingTagWaiterCountForTests(), 0, 'the open waiter is abandoned');
    assert.equal(hasPending(open), false, 'stashed state cleared on abandonment');
    assert.equal(lc.pendingLateActivations, 0, 'late-activation settled exactly once');
    assert.equal(lc.completed, false, 'a failed stream never completes');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);

    // A later class definition must neither activate the abandoned root nor
    // resurrect completion.
    defineTag('my-open');
    await flush();
    assert.deepEqual(activated, [], 'abandoned root is never activated');
    assert.equal(__getLifecycleStateForTests().completed, false, 'still no completion after late define');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
  });

  test('a truncated stream (DOMContentLoaded before terminal) clears pending state and never completes', async () => {
    __installTruncationGuardForTests();

    // A committed non-terminal boundary with an undefined tag: the waiter
    // holds the gate open.
    const activated: string[] = [];
    const late = element('my-trunc', { hook() { activated.push('x'); } });
    const b = buildBoundary(0, 0, [late], { state: {} });
    enqueue(b.sentinel);
    await flush();
    assert.equal(__pendingTagWaiterCountForTests(), 1);
    assert.equal(__getLifecycleStateForTests().completed, false);

    // The document finishes parsing without a terminal boundary: truncated.
    fireDomContentLoaded();
    await flush();

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true, 'truncation halts the stream');
    assert.equal(lc.streamingGateAborted, true, 'gate aborted on truncation');
    assert.equal(__pendingTagWaiterCountForTests(), 0, 'waiter abandoned on truncation');
    assert.equal(hasPending(late), false, 'stashed state cleared on truncation');
    assert.equal(lc.pendingLateActivations, 0, 'late-activation settled exactly once');
    assert.equal(lc.completed, false, 'a truncated stream never completes');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);

    // A class defined after truncation must not activate or complete.
    defineTag('my-trunc');
    await flush();
    assert.deepEqual(activated, [], 'root abandoned by truncation is never activated');
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
  });

  test('pre-sentinel truncation abandons roots found only by the failure walk', async () => {
    __installTruncationGuardForTests();
    let abandoned = 0;
    const orphan = element('my-pre-sentinel', {
      attrs: { 'data-ws': '' },
      hook() {},
      abandon() { abandoned++; },
    });
    const root = body();
    link(root, [orphan]);

    fireDomContentLoaded();
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assert.equal(abandoned, 1);
    assert.equal(hasWs(orphan), false);
    assert.equal(documentWalkCalls > 0, true);
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('a truncation guard installed after DOMContentLoaded halts and cleans immediately', async () => {
    const late = element('my-late-truncation', { attrs: { 'data-ws': '' }, hook() {} });
    const b = buildBoundary(0, 0, [late], { state: { pending: true } });
    enqueue(b.sentinel);
    await flush();
    assert.equal(hasPending(late), true);

    setDocumentReadyState('complete');
    __installTruncationGuardForTests();
    await flush();

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), true);
    assert.equal(hasPending(late), false);
    assert.equal(hasWs(late), false);
    assert.equal(__pendingUndefinedRootCountForTests(), 0);
    assert.equal(lc.pendingLateActivations, 0);
    assert.equal(lc.streamingGateAborted, true);
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
  });

  test('a complete late install lets an already-queued valid terminal commit first', async () => {
    const terminal = buildMarkerless(0, 1, {});
    enqueue(terminal.sentinel);
    setDocumentReadyState('complete');
    __installTruncationGuardForTests();
    await flush();

    const lc = __getLifecycleStateForTests();
    assert.equal(__isHaltedForTests(), false, 'the late guard must not abort a valid terminal');
    assert.equal(lc.streamingGateAborted, false);
    assert.equal(lc.terminalReached, true);
    assert.equal(lc.completed, true);
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), true);
  });

  test('a stale DOMContentLoaded guard no-ops after a coordinator reset', async () => {
    __installTruncationGuardForTests();
    // Reset bumps the coordinator generation; the already-registered guard
    // captured the prior generation, so firing it must be inert.
    __resetStreamingCoordinatorForTests();
    __resetLifecycleForTests();
    beginStreamingGate();

    fireDomContentLoaded();
    await flush();

    assert.equal(__isHaltedForTests(), false, 'a stale truncation guard must not halt fresh state');
    assert.equal(__getLifecycleStateForTests().streamingGateAborted, false, 'stale guard does not abort');
  });

  // ── Direct boundary state (no global swap, no per-root wrapper) ─────

  test('boundary state is handed to the activation hook, never published globally', async () => {
    let received: Record<string, unknown> | undefined | 'unset' = 'unset';
    const root = element('my-direct', { hook(state) { received = state; } });
    const b = buildBoundary(0, 0, [root], { state: { a: 1 } });

    predefine('my-direct');
    enqueue(b.sentinel);
    await flush();

    assert.deepEqual(received, { a: 1 }, 'hook receives its own boundary state directly');
    // applyBootstrapGlobals skips `state`, so a committed boundary retains no
    // state on the global handoff.
    assert.equal(webuiGlobal().state, undefined, 'boundary state is never published on window.__webui');
  });

  test('two boundaries activate with their own distinct state', async () => {
    const received: Array<Record<string, unknown> | undefined> = [];
    const r0 = element('my-two', { hook(state) { received.push(state); } });
    const b0 = buildBoundary(0, 0, [r0], { state: { which: 'first' } });
    predefine('my-two');
    enqueue(b0.sentinel);
    await flush();

    const r1 = element('my-two', { hook(state) { received.push(state); } });
    const b1 = buildBoundary(1, 0, [r1], { state: { which: 'second' } });
    enqueue(b1.sentinel);
    await flush();

    assert.deepEqual(received, [{ which: 'first' }, { which: 'second' }], 'each root sees its own boundary state');
    assert.equal(webuiGlobal().state, undefined, 'neither boundary leaks state globally');
  });

  test('a delayed (undefined-tag) root activates with its own stashed state, even after a later boundary', async () => {
    let received: Record<string, unknown> | undefined | 'unset' = 'unset';
    const late = element('my-delayed', { hook(state) { received = state; } });
    const b0 = buildBoundary(0, 0, [late], { state: { seq: 0 } });
    enqueue(b0.sentinel);
    await flush();
    assert.equal(hasPending(late), true, 'undefined-tag root stashed its own state');

    // A later boundary commits with different state; the global handoff still
    // never carries state, and the delayed root must not pick up this one.
    const other = element('my-other', { hook() {} });
    const b1 = buildBoundary(1, 0, [other], { state: { seq: 1 } });
    predefine('my-other');
    enqueue(b1.sentinel);
    await flush();

    defineTag('my-delayed');
    await flush();
    assert.deepEqual(received, { seq: 0 }, 'the delayed root activates with the state its own boundary carried');
  });

  test('reconstructs independently arriving state deltas without mutating an earlier delayed root', async () => {
    let delayedState: Record<string, unknown> | undefined;
    let currentState: Record<string, unknown> | undefined;
    const delayed = element('state-ref-delayed', {
      hook(state) {
        delayedState = state;
      },
    });
    const first = buildBoundary(0, 0, [delayed], {
      state: { todos: [{ id: 1 }] },
    });
    enqueue(first.sentinel);
    await flush();

    const current = element('state-ref-current', {
      hook(state) {
        currentState = state;
      },
    });
    predefine('state-ref-current');
    const second = buildUpdatableBoundary(1, 1, [current], {
      stateRef: 0,
      stateDelta: { toolbar: { active: true } },
    });
    enqueue(second.sentinel);
    await flush();

    assert.deepEqual(currentState, {
      todos: [{ id: 1 }],
      toolbar: { active: true },
    });
    defineTag('state-ref-delayed');
    await flush();
    assert.deepEqual(
      delayedState,
      { todos: [{ id: 1 }] },
      'a later delta must not mutate the referenced boundary state',
    );
  });

  test('keeps range-state references independent from updatable boundary patches', async () => {
    const updates: Array<Record<string, unknown>> = [];
    const firstRoot = element('state-ref-updatable', {
      hook() {},
      setState(state) {
        updates.push(state);
      },
    });
    predefine('state-ref-updatable');
    enqueue(buildUpdatableBoundary(
      0,
      0,
      [firstRoot],
      { state: { shared: 'base' } },
    ).sentinel);
    await flush();

    enqueue(buildStateUpdate(1, 0, { shared: 'updated' }).sentinel);
    await flush();

    let secondState: Record<string, unknown> | undefined;
    const secondRoot = element('state-ref-second', {
      hook(state) {
        secondState = state;
      },
    });
    predefine('state-ref-second');
    enqueue(buildUpdatableBoundary(
      2,
      1,
      [secondRoot],
      { stateRef: 0, stateDelta: { local: true } },
    ).sentinel);
    await flush();

    assert.deepEqual(updates, [{ shared: 'updated' }]);
    assert.deepEqual(secondState, { shared: 'base', local: true });
    enqueue(buildMarkerless(3, 1, {}).sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), false);
  });

  test('a boundary carrying no state stashes presence and activates with undefined', async () => {
    let received: Record<string, unknown> | undefined | 'unset' = 'unset';
    const late = element('my-nostate', { hook(state) { received = state; } });
    // Bootstrap with no `state` key at all.
    const b = buildBoundary(0, 0, [late], {});
    enqueue(b.sentinel);
    await flush();

    // Presence is recorded even though the state is undefined (no wrapper).
    assert.equal(hasPending(late), true, 'a stateless boundary still records the stash by property presence');

    defineTag('my-nostate');
    await flush();
    assert.equal(received, undefined, 'a stateless boundary activates its root with undefined state');
    assert.equal(hasPending(late), false, 'stash consumed on activation');
  });

  // ── data-ws streamed-host marker cleanup on reject paths ───────────

  test('a rejected (malformed) boundary strips data-ws from its roots, keeping them', async () => {
    const root0 = element('my-ws', { attrs: { 'data-ws': '' }, hook() {} });
    assert.equal(hasWs(root0), true, 'root starts marked as a streamed host');
    const b = buildRawBoundary(0, '[0,0,{', [root0]);

    enqueue(b.sentinel);
    await flush();
    assert.equal(__isHaltedForTests(), true);
    assertScaffoldCleaned(b);
    assert.equal(hasWs(root0), false, 'data-ws stripped from a rejected boundary root');
    assert.equal(root0.parentNode, b.root, 'the root itself is preserved');
  });

  test('an out-of-order boundary strips data-ws from its roots', async () => {
    const root0 = element('my-ws-ooo', { attrs: { 'data-ws': '' }, hook() {} });
    // Expecting sequence 0, but this boundary claims 1: rejected + cleaned.
    const b = buildBoundary(1, 0, [root0], { state: {} });
    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assertScaffoldCleaned(b);
    assert.equal(hasWs(root0), false, 'data-ws stripped from an out-of-order boundary root');
  });

  test('fail() strips data-ws from abandoned undefined-tag roots', async () => {
    const late = element('my-ws-abandon', { attrs: { 'data-ws': '' }, hook() {} });
    const b0 = buildBoundary(0, 0, [late], { state: {} });
    enqueue(b0.sentinel);
    await flush();
    assert.equal(hasPending(late), true);
    assert.equal(hasWs(late), true, 'a deferred undefined-tag root keeps data-ws until activation');

    // Halt via a malformed follow-up boundary.
    const bad = buildRawBoundary(1, '[1,0,{', []);
    enqueue(bad.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assert.equal(hasPending(late), false, 'stashed state cleared on abandonment');
    assert.equal(hasWs(late), false, 'data-ws stripped from an abandoned pending root');
  });

  test('truncation strips data-ws from abandoned undefined-tag roots', async () => {
    __installTruncationGuardForTests();
    const late = element('my-ws-trunc', { attrs: { 'data-ws': '' }, hook() {} });
    const b = buildBoundary(0, 0, [late], { state: {} });
    enqueue(b.sentinel);
    await flush();
    assert.equal(hasWs(late), true);

    fireDomContentLoaded();
    await flush();

    assert.equal(__isHaltedForTests(), true);
    assert.equal(hasPending(late), false, 'stashed state cleared on truncation');
    assert.equal(hasWs(late), false, 'data-ws stripped from a truncation-abandoned root');
  });

  // ── Centralized successful-path data-ws removal (invokeActivationHook) ──

  test('a committed defined root with no activation hook is a fatal missing-template failure', async () => {
    const root = element('my-nohook', { attrs: { 'data-ws': '' } });
    const b = buildBoundary(0, 0, [root], { state: {} });

    predefine('my-nohook');
    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    assert.equal(__isHaltedForTests(), true);
    assert.equal(__getLifecycleStateForTests().completed, false);
    assert.equal(hasWs(root), false, 'fatal cleanup strips data-ws');
    assert.equal(root.parentNode, b.root, 'the root itself is retained');
    assert.equal(hasPending(root), false);
  });

  test('an explicit missing-template activation outcome halts without completion', async () => {
    const root = element('my-missing-meta', {
      attrs: { 'data-ws': '' },
      activationOutcome: ACTIVATION_MISSING_TEMPLATE,
      hook() {},
    });
    const b = buildBoundary(0, 0, [root], { state: {} });
    predefine('my-missing-meta');

    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    assert.equal(__isHaltedForTests(), true);
    assert.equal(hasWs(root), false);
    assert.equal(__getLifecycleStateForTests().completed, false);
    assert.equal(dispatchedEvents.some((e) => e.type === 'webui:hydration-complete'), false);
  });

  test('a committed root whose activation hook THROWS still loses its data-ws marker and is isolated', async () => {
    const survivor: string[] = [];
    const thrower = element('my-throw', {
      attrs: { 'data-ws': '' },
      hook() {
        throw new Error('activation boom');
      },
    });
    const ok = element('my-after', { attrs: { 'data-ws': '' }, hook() { survivor.push('my-after'); } });
    const b = buildBoundary(0, 0, [thrower, ok], { state: {} });

    predefine('my-throw', 'my-after');
    const previousError = console.error;
    console.error = () => {};
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      console.error = previousError;
    }

    assert.equal(__isHaltedForTests(), false, 'one hook throwing does not halt the well-formed stream');
    assert.equal(hasWs(thrower), false, 'data-ws stripped even when the hook threw');
    assert.equal(thrower.parentNode, b.root, 'the throwing root is retained');
    assert.deepEqual(survivor, ['my-after'], 'a later root in the same boundary still activates');
    assert.equal(hasWs(ok), false, 'the surviving root also loses its marker');
  });

  test('a stateless static opt-out is not retained for updates', async () => {
    // A compiler-owned static host defines the hook but returns without
    // activating ($sb() === false). The coordinator
    // must still strip its marker so the committed host is not left deferred.
    let called = false;
    const host = element('my-optout', {
      attrs: { 'data-ws': '' },
      activationOutcome: ACTIVATION_STATIC_HOST_OPT_OUT,
      hook() {
        called = true; // opts out: records the call but performs no activation
      },
    });
    const initial = buildUpdatableBoundary(0, 0, [host], { state: {} });
    const patch = buildStateUpdate(1, 0, { count: 2 });

    predefine('my-optout');
    enqueue(initial.sentinel);
    enqueue(patch.sentinel);
    await flush();

    assert.equal(called, true, 'the opt-out hook was still invoked');
    assert.equal(__isHaltedForTests(), false);
    assert.equal(hasWs(host), false, 'data-ws stripped from a committed opt-out root');
    assert.equal(host.parentNode, initial.root, 'the opt-out root remains in the DOM');
  });

  // ── Shared activation-outcome contract (`streaming-mode.ts`) ─────────

  test('every shared activation outcome drives its own coordinator behavior', async () => {
    interface OutcomeCase {
      readonly label: string;
      readonly outcome: number;
      readonly halts: boolean;
      readonly keepsMarker: boolean;
      readonly retainedBehindBarrier: number;
    }
    // One table so a new outcome cannot be added to `streaming-mode.ts` with
    // only one of the two sides taught how to handle it.
    const cases: readonly OutcomeCase[] = [
      {
        label: 'activated',
        outcome: ACTIVATION_ACTIVATED,
        halts: false,
        keepsMarker: false,
        retainedBehindBarrier: 0,
      },
      {
        label: 'static-host opt-out',
        outcome: ACTIVATION_STATIC_HOST_OPT_OUT,
        halts: false,
        keepsMarker: false,
        retainedBehindBarrier: 0,
      },
      {
        label: 'missing template',
        outcome: ACTIVATION_MISSING_TEMPLATE,
        halts: true,
        keepsMarker: false,
        retainedBehindBarrier: 0,
      },
      {
        label: 'ancestor barrier',
        outcome: ACTIVATION_ANCESTOR_BARRIER,
        halts: false,
        keepsMarker: true,
        retainedBehindBarrier: 1,
      },
    ];

    for (const [index, spec] of cases.entries()) {
      // A halting case would reject every later boundary, so each case gets the
      // same fresh coordinator `beforeEach` hands the other tests.
      __resetStreamingCoordinatorForTests();
      __resetLifecycleForTests();
      beginStreamingGate();

      const tag = `outcome-case-${index}`;
      let invoked = 0;
      const root = element(tag, {
        attrs: { 'data-ws': '' },
        activationOutcome: spec.outcome,
        hook() {
          invoked++;
        },
      });
      const b = buildBoundary(0, 0, [root], { state: {} });
      predefine(tag);

      const previousError = console.error;
      console.error = () => {};
      try {
        enqueue(b.sentinel);
        await flush();
      } finally {
        console.error = previousError;
      }

      assert.equal(invoked, 1, `${spec.label}: the hook runs exactly once`);
      assert.equal(
        __isHaltedForTests(),
        spec.halts,
        `${spec.label}: only an undecodable root may halt the stream`,
      );
      assert.equal(
        hasWs(root),
        spec.keepsMarker,
        `${spec.label}: a root still owned by a barrier keeps its marker`,
      );
      assert.equal(
        __pendingBarrierRootCountForTests(),
        spec.retainedBehindBarrier,
        `${spec.label}: only an ancestor barrier retains the root`,
      );
      assert.equal(
        __pendingTagWaiterCountForTests(),
        0,
        `${spec.label}: an already-defined tag never opens a definition waiter`,
      );
    }
  });

  test('an ancestor barrier is retained separately from a definition deferral', async () => {
    // Both outcomes stop the walk from descending, and both once shared the
    // value 4. The two retention sets are what tell them apart.
    const barrier = element('shared-code-barrier', {
      attrs: { 'data-ws': '' },
      activationOutcome: ACTIVATION_ANCESTOR_BARRIER,
      hook() {},
    });
    const undefinedRoot = element('shared-code-undefined', {
      attrs: { 'data-ws': '' },
      hook() {},
    });
    const b = buildBoundary(0, 0, [barrier, undefinedRoot], { state: {} });
    predefine('shared-code-barrier');

    enqueue(b.sentinel);
    await flush();

    assert.equal(__isHaltedForTests(), false);
    assert.equal(
      __pendingBarrierRootCountForTests(),
      1,
      'the barrier root is held by the barrier set, not by a tag waiter',
    );
    assert.equal(
      __pendingTagWaiterCountForTests(),
      1,
      'the undefined root is held by a tag waiter, not by the barrier set',
    );
    assert.equal(__pendingUndefinedRootCountForTests(), 1);
    assert.equal(hasWs(barrier), true, 'a barrier still owns its root');
    assert.equal(hasWs(undefinedRoot), true, 'an undefined root stays dormant');
  });

  test('an unrecognized activation outcome fails closed with its own reason', async () => {
    const root = element('my-bogus-outcome', {
      attrs: { 'data-ws': '' },
      activationOutcome: 99,
      hook() {},
    });
    const b = buildBoundary(0, 0, [root], { state: {} });
    predefine('my-bogus-outcome');

    const logged = captureErrors();
    try {
      enqueue(b.sentinel);
      await flush();
    } finally {
      logged.restore();
    }

    assert.equal(
      __isHaltedForTests(),
      true,
      'an outcome the coordinator cannot decode must not be silently absorbed',
    );
    assertLogged(logged.messages, 'unrecognized streaming activation outcome 99');
    assert.equal(
      logged.messages.some((m) => m.includes('template metadata missing')),
      false,
      'an unknown outcome must not masquerade as missing metadata',
    );
    assert.equal(hasWs(root), false, 'fatal cleanup strips the marker');
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('an unrecognized outcome from a late definition resume fails closed', async () => {
    const root = element('my-late-bogus', {
      activationOutcome: 42,
      hook() {},
    });
    const b = buildBoundary(0, 0, [root], { state: {} });

    enqueue(b.sentinel);
    await flush();
    assert.equal(__pendingTagWaiterCountForTests(), 1, 'the undefined tag defers first');
    assert.equal(__isHaltedForTests(), false);

    const logged = captureErrors();
    try {
      defineTag('my-late-bogus');
      await flush();
    } finally {
      logged.restore();
    }

    assert.equal(__isHaltedForTests(), true);
    assertLogged(logged.messages, 'unrecognized streaming activation outcome 42');
    assert.equal(hasWs(root), false, 'the abandoned root loses its marker');
    assert.equal(__getLifecycleStateForTests().completed, false);
  });

  test('an unrecognized outcome from a barrier release fails closed', async () => {
    let parentActive = false;
    const child = element('barrier-bogus-child', {
      hook() {
        return parentActive ? 77 : ACTIVATION_ANCESTOR_BARRIER;
      },
    });
    const parent = element('barrier-bogus-parent', {
      hook() {
        parentActive = true;
      },
    });
    // `enclosingMarker: 1` mismatches span 0, so the child has no bypass and is
    // genuinely retained until the span completes.
    const scenario = buildSpanScenario(parent, child, { enclosingMarker: 1 });
    predefine('barrier-bogus-child', 'barrier-bogus-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.equal(__pendingBarrierRootCountForTests(), 1);
    assert.equal(__isHaltedForTests(), false);

    const logged = captureErrors();
    try {
      enqueue(scenario.spanSentinel);
      await flush();
    } finally {
      logged.restore();
    }

    assert.equal(__isHaltedForTests(), true);
    assertLogged(logged.messages, 'unrecognized streaming activation outcome 77');
    assert.equal(__pendingBarrierRootCountForTests(), 0, 'the retained root is released');
    assert.equal(hasStreamingAttrs(child), false, 'fatal cleanup strips its markers');
  });

  test('out-of-band barrier resume walks skipped descendants with retained state and pending boundary patches', async () => {
    let parentHydrated = false;
    let staticActivations = 0;
    let innerActivations = 0;
    const staticPatches: Array<Record<string, unknown>> = [];
    const innerStates: Array<Record<string, unknown> | undefined> = [];
    const innerPatches: Array<Record<string, unknown>> = [];

    const inner = element('lazy-inner-interactive', {
      attrs: { 'data-ws': '' },
      hook(state) {
        innerActivations++;
        innerStates.push(state);
        return ACTIVATION_ACTIVATED;
      },
      setState(patch) {
        innerPatches.push({ ...patch });
      },
    });
    const staticHost = element('lazy-mid-static', {
      attrs: { 'data-ws': '' },
      children: [inner],
      hook() {
        if (!parentHydrated) return ACTIVATION_ANCESTOR_BARRIER;
        staticActivations++;
        return ACTIVATION_STATIC_HOST_OPT_OUT;
      },
      setState(patch) {
        staticPatches.push({ ...patch });
      },
    });
    const lazyParent = element('lazy-outer-parent', {
      attrs: { 'data-ws': '' },
      children: [staticHost],
      hook() {
        // Streamed-lazy host: returns ACTIVATION_ACTIVATED while staying unhydrated.
        return ACTIVATION_ACTIVATED;
      },
      setState() {},
    });

    predefine('lazy-outer-parent', 'lazy-mid-static', 'lazy-inner-interactive');
    const b = buildUpdatableBoundary(0, 0, [lazyParent], { state: { label: 'init', count: 1 } });
    enqueue(b.sentinel);
    await flush();

    assert.equal(hasWs(lazyParent), false, 'lazy parent consumes data-ws');
    assert.equal(hasWs(staticHost), true, 'static host stays deferred behind lazy parent barrier');
    assert.equal(hasWs(inner), true, 'marked descendant inside static host is skipped while static host is deferred');
    assert.equal(innerActivations, 0);
    assert.equal(__pendingBarrierRootCountForTests(), 1);

    // Boundary update arrives BEFORE lazyParent hydrates.
    const upd1 = buildStateUpdate(1, 0, { count: 2 });
    enqueue(upd1.sentinel);
    await flush();
    assert.equal(staticPatches.length, 0);
    assert.equal(innerPatches.length, 0);

    // Lazy parent finishes hydrating and resumes its barrier-deferred static child out-of-band.
    parentHydrated = true;
    assert.equal(resumeStreamingRoot!(staticHost as unknown as Element), true);

    assert.equal(staticActivations, 1);
    assert.equal(innerActivations, 1, 'skipped marked descendant must activate when static barrier root resumes');
    assert.equal(hasWs(staticHost), false);
    assert.equal(hasWs(inner), false, 'descendant must clear data-ws after activation');
    assert.deepEqual(innerStates, [{ label: 'init', count: 1 }]);
    assert.deepEqual(staticPatches, [{ count: 2 }], 'static host must receive buffered boundary patch');
    assert.deepEqual(innerPatches, [{ count: 2 }], 'descendant must receive buffered boundary patch before it is cleared');
    assert.equal(__pendingBarrierRootCountForTests(), 0);

    // Subsequent live boundary updates reach both staticHost and inner.
    const upd2 = buildStateUpdate(2, 0, { count: 3 });
    enqueue(upd2.sentinel);
    await flush();
    assert.deepEqual(staticPatches, [{ count: 2 }, { count: 3 }]);
    assert.deepEqual(innerPatches, [{ count: 2 }, { count: 3 }]);
  });

  test('in-range barrier retry continues into descendants without double-activating them', async () => {
    let parentActive = false;
    let midActivations = 0;
    let innerActivations = 0;

    const inner = element('inrange-inner-item', {
      attrs: { 'data-ws': '' },
      hook() {
        innerActivations++;
        return ACTIVATION_ACTIVATED;
      },
    });
    const child = element('inrange-mid-static', {
      children: [inner],
      hook() {
        if (!parentActive) return ACTIVATION_ANCESTOR_BARRIER;
        midActivations++;
        return ACTIVATION_STATIC_HOST_OPT_OUT;
      },
    });
    const parent = element('inrange-span-parent', {
      hook() {
        parentActive = true;
      },
    });
    const scenario = buildSpanScenario(parent, child, { enclosingMarker: 1 });
    predefine('inrange-inner-item', 'inrange-mid-static', 'inrange-span-parent');

    enqueue(scenario.boundarySentinel);
    await flush();
    assert.equal(__pendingBarrierRootCountForTests(), 1);
    assert.equal(midActivations, 0);
    assert.equal(innerActivations, 0);

    // Completing the span triggers the in-range retry via activateMarkedElement: each activates once.
    enqueue(scenario.spanSentinel);
    await flush();
    assert.equal(midActivations, 1);
    assert.equal(innerActivations, 1, 'in-range retry must activate descendant exactly once');
    assert.equal(hasWs(child), false);
    assert.equal(hasWs(inner), false);
    assert.equal(__pendingBarrierRootCountForTests(), 0);
  });
});
