// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { after, test } from 'node:test';
import { whenRendered } from './render-completion.js';
import { evaluateCondition } from './template-conditions.js';
import type { CondSlot, TemplateInstance } from './element/types.js';
import type { LazyCondHandle } from './lazy-runtime.js';
import type { CompiledCondition, CompiledConditionalMeta, TemplateMeta } from './template-types.js';

interface FakeScript {
  nonce: string;
  textContent: string;
  remove(): void;
}

const requests: { url: string; priority?: string }[] = [];
const responses = new Map<string, () => Response | Promise<Response>>();
const idleCallbacks: (() => void)[] = [];
const scripts: FakeScript[] = [];
const documentListeners = new Map<string, (event: Event) => void>();
const reported: unknown[] = [];
const restore: [string, PropertyDescriptor | undefined][] = [];

function setGlobal(name: string, value: unknown): void {
  restore.push([name, Object.getOwnPropertyDescriptor(globalThis, name)]);
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
}

const browser = Object.assign(new EventTarget(), {
  __webui: { nonce: 'pack-nonce', inventory: '10' } as NonNullable<Window['__webui']>,
});
// `lazy.js` extends `TemplateElement extends HTMLElement` at module scope.
setGlobal('HTMLElement', class {});
setGlobal('window', browser);
setGlobal('document', {
  readyState: 'complete',
  head: {
    appendChild(script: FakeScript): void {
      scripts.push(script);
      new Function(script.textContent)();
    },
  },
  createElement: (): FakeScript => ({ nonce: '', textContent: '', remove() {} }),
  querySelector: () => null,
  getElementById: () => null,
  addEventListener(type: string, listener: (event: Event) => void): void {
    documentListeners.set(type, listener);
  },
});
setGlobal('fetch', async (url: string, init?: { priority?: string; signal?: unknown }): Promise<Response> => {
  if (!(init?.signal instanceof AbortSignal)) throw new Error('pack requests need a deadline');
  requests.push({ url, priority: init?.priority });
  return responses.get(url)?.() ?? new Response('missing', { status: 404 });
});
setGlobal('requestIdleCallback', (callback: () => void): number => idleCallbacks.push(callback));
setGlobal('reportError', (error: unknown): void => { reported.push(error); });

after(() => {
  for (const [name, descriptor] of restore.reverse()) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else Reflect.deleteProperty(globalThis, name);
  }
});

function region(owner: string, ordinal = 0): string {
  return `${owner}::lazy:@${ordinal}`;
}

function pack(owner: string, extra: Record<string, unknown> = {}): Record<string, unknown> {
  const id = region(owner);
  return {
    type: 'webui-pack',
    version: 1,
    fragment: id,
    inventory: '02',
    styleInventory: '',
    required: [id],
    bits: { [id]: 1 },
    templates: { [id]: { v: 8, f: id, o: owner, e: 1, h: '<p></p>', c: [[[[0], [0]], -1, [0, 0]]], p: ['open'], b: [{ h: '<i></i>' }] } },
    ...extra,
  };
}

function serve(url: string, body: Record<string, unknown>): void {
  responses.set(url, () => new Response(JSON.stringify(body), {
    headers: { 'Content-Type': 'application/json' },
  }));
}

function runIdle(): void {
  for (const callback of idleCallbacks.splice(0)) callback();
}

const tick = (): Promise<void> => new Promise(resolve => setTimeout(resolve, 0));

async function until(check: () => unknown): Promise<void> {
  for (let i = 0; i < 100 && !check(); i++) await tick();
  assert.ok(check());
}

/** Hold a pack's install after its templates are published, until `release()`. */
function holdResources(): { release(): void; restore(): void } {
  let release!: () => void;
  const prepared = new Promise<void>(resolve => { release = resolve; });
  const target = browser as unknown as Window;
  target.__webuiPrepareResources = () => prepared;
  return { release, restore: () => { delete target.__webuiPrepareResources; } };
}

/** A compiled conditional entry for a lazy region with a prefetch trigger. */
function lazyCondition(id: string, trigger: 1 | 2 | 3 | 4): CompiledConditionalMeta {
  return [[[0], [0]], id, [0, 0], trigger];
}

/** A lazy handle in a live owner instance unless `detached`. */
function bindingFor(id: string, detached = false): LazyCondHandle {
  const anchor = { parentNode: {} } as unknown as Comment;
  const owner = {
    meta: { h: '', c: [[[() => true, []], id, [0, 0]]] },
    container: null,
    nodes: [],
    targets: [],
    conds: (detached ? [] : [anchor]) as CondSlot[],
    repeats: [],
  } as TemplateInstance;
  return runtime.getLazyHandle(owner, 0, id);
}

const registry = (): Record<string, TemplateMeta> => browser.__webui.templates ?? {};
let runtime: typeof import('./lazy-runtime.js');

test('the core needs lazy.js and the runtime owns hostless fragments and their blocks', async () => {
  const contract = await import('./lazy-contract.js');
  assert.equal(contract.findLazyFragment('x::lazy:@0', 'x'), undefined);
  assert.equal(contract.lazyBlockOwner({ h: '' }), undefined);
  assert.throws(
    () => contract.requireLazyFragment('x::lazy:@0', 'x'),
    /Import lazy\.webui\.js before activating lazy UI/,
  );
  await import('./lazy-entry.js');
  runtime = await import('./lazy-runtime.js');
  const id = region('app-shell');
  const meta: TemplateMeta = { v: 8, f: id, o: 'app-shell', e: 1, h: '<p></p>', b: [{ h: '<span></span>' }] };
  (browser.__webui.templates ??= {})[id] = meta;
  assert.equal(contract.requireLazyFragment(id, 'app-shell'), meta);
  assert.equal(contract.lazyBlockOwner(meta), meta);
  assert.equal(contract.lazyBlockOwner(meta.b![0]), meta);
  assert.throws(() => contract.requireLazyFragment(id, 'other-owner'), /does not belong to <other-owner>/);
  assert.throws(() => contract.requireLazyFragment('missing::lazy:@0', 'app-shell'), /is missing/);
  registry()['wrong-identity'] = meta;
  assert.throws(() => contract.requireLazyFragment('wrong-identity', 'app-shell'), /Invalid fragment/);
});

test('a pack loads once, uses compiled condition data without scripts, and merges its inventory', async () => {
  const id = region('pack-owner');
  const url = '_webui/packs/pack-owner.0001.json';
  serve(url, pack('pack-owner'));
  await Promise.all([runtime.load(id, url), runtime.load(id, url)]);
  assert.deepEqual(requests, [{ url, priority: 'auto' }]);
  const template = registry()[id];
  assert.equal(evaluateCondition(template.c![0][0] as CompiledCondition, idx => template.p![idx] === 'open', undefined), true);
  assert.equal(scripts.length, 0);
  assert.equal(browser.__webui.inventory, '12');
  await runtime.load(id, url);
  assert.equal(requests.length, 1, 'a registered region needs no request');
});

test('transient pack failures retry on the next load while terminal failures stay cached', async () => {
  const transientId = region('retry-owner');
  const transientUrl = '_webui/packs/retry-owner.0002.json';
  requests.length = 0;
  responses.set(transientUrl, () => new Response('unavailable', { status: 503 }));
  await assert.rejects(runtime.load(transientId, transientUrl), /failed with HTTP 503/);
  serve(transientUrl, pack('retry-owner'));
  await runtime.load(transientId, transientUrl);
  assert.equal(requests.length, 2);
  assert.ok(registry()[transientId]);

  // Terminal pack failures: HTTP 404, HTTP 410, wrong fragment, wrong version, wrong type.
  const cases: [ordinal: number, suffix: string, respond: () => Response, pattern: RegExp][] = [
    [1, '404', () => new Response('missing', { status: 404 }), /failed with HTTP 404/],
    [2, '410', () => new Response('gone', { status: 410 }), /failed with HTTP 410/],
    [3, 'fragment', () => new Response(JSON.stringify(pack('retry-owner', { fragment: region('other-owner') }))), /is not the template pack for lazy region/],
    [4, 'version', () => new Response(JSON.stringify(pack('retry-owner', { version: 2 }))), /Serve packs from the same build/],
    [5, 'type', () => new Response(JSON.stringify(pack('retry-owner', { type: 'other' }))), /is not the template pack for lazy region/],
  ];
  for (const [ordinal, suffix, respond, pattern] of cases) {
    const id = region('retry-owner', ordinal);
    const url = `_webui/packs/retry-owner.terminal-${suffix}.json`;
    requests.length = 0;
    responses.set(url, respond);
    await assert.rejects(runtime.load(id, url), pattern);
    // Subsequent loads reject from cache without issuing another network fetch.
    await assert.rejects(runtime.load(id, url), pattern);
    assert.equal(requests.length, 1, `${suffix} failure must not refetch`);
    assert.equal(registry()[id], undefined);
    responses.delete(url);
  }
});

test('templates the page already owns are neither replaced nor re-executed', async () => {
  const id = region('shared-owner');
  const url = '_webui/packs/shared-owner.0003.json';
  const owned: TemplateMeta = { v: 8, h: '<b>page</b>' };
  registry()['shared-card'] = owned;
  const scriptCount = scripts.length;
  const base = pack('shared-owner');
  serve(url, {
    ...base,
    templates: { ...base.templates as object, 'shared-card': { v: 8, h: '<b>pack</b>' } },
  });
  await runtime.load(id, url);
  assert.equal(registry()['shared-card'], owned);
  assert.ok(registry()[id]);
  assert.equal(scripts.length, scriptCount, 'registering a condition plan must not insert a script');
});

test('templates only the template cache holds are registered again before their bits merge', async () => {
  const id = region('cached-owner');
  const url = '_webui/packs/cached-owner.0014.json';
  const cached: TemplateMeta = { v: 8, h: '<b>cached</b>' };
  const retained: string[] = [];
  (browser as unknown as Window).__webuiRetainTemplate = (tag: string): TemplateMeta | undefined => {
    if (tag !== 'cached-card') return undefined;
    retained.push(tag);
    registry()[tag] = cached;
    return cached;
  };
  const base = pack('cached-owner');
  serve(url, {
    ...base,
    templates: { ...base.templates as object, 'cached-card': { v: 8, h: '<b>pack</b>' } },
  });
  await runtime.load(id, url);
  assert.deepEqual(retained, ['cached-card']);
  assert.equal(registry()['cached-card'], cached, 'the page strongly owns the template its bit names');
});

test('regions no binding shows are released at idle and revived while their metadata lives', () => {
  const id = region('pack-owner');
  const template = registry()[id];
  const handle = bindingFor(id);
  const active = { meta: { h: '' } } as TemplateInstance;
  const anchor = {} as Comment;
  handle[0].conds[0] = active;
  runtime.opened(id, handle);
  runtime.opened(id, handle);
  runtime.disposed();
  runIdle();
  assert.equal(registry()[id], template, 'a shown region is kept');

  handle[0].conds[0] = anchor;
  runtime.disposed();
  handle[0].conds[0] = active;
  runIdle();
  assert.equal(registry()[id], template, 'a region reopened before idle is kept');

  // Disposing an owner clears the slot of every conditional it contains.
  handle[0].conds[0] = anchor;
  runtime.disposed();
  runIdle();
  assert.equal(registry()[id], undefined);
  assert.equal(browser.__webui.inventory, '10', 'release clears exactly the region bit');
  assert.equal(runtime.resolve(id, 'pack-owner'), undefined, 'a lookup does not pin a released region');
  assert.equal(registry()[id], undefined);
  assert.equal(runtime.resolve(id, 'pack-owner', true), template, 'mounting revives it');
  assert.equal(registry()[id], template);
  assert.equal(browser.__webui.inventory, '12');
});

test('regions the page or a prefetch registered are never tracked or released', () => {
  const id = region('app-shell');
  const handle = bindingFor(id);
  handle[0].conds[0] = { meta: { h: '' } } as TemplateInstance;
  runtime.opened(id, handle);
  handle[0].conds[0] = {} as Comment;
  const before = idleCallbacks.length;
  runtime.disposed();
  assert.equal(idleCallbacks.length, before, 'nothing to check');
  assert.ok(registry()[id]);
});

test('never-opened packs stay warm; closing releases only the root, not ordinary pack templates', async () => {
  const id = region('policy-owner');
  const child = 'policy-child';
  const url = '_webui/packs/policy-owner.json';
  const base = pack('policy-owner');
  const templates = { ...base.templates as Record<string, TemplateMeta> };
  templates[id] = { ...templates[id], d: [child] };
  templates[child] = { v: 8, h: '<p>shared</p>' };
  serve(url, { ...base, templates, required: [id, child], inventory: '06', bits: { [id]: 1, [child]: 2 } });
  const saved = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  Object.defineProperty(globalThis, 'customElements', { configurable: true, value: { get: () => true } });
  try {
    await runtime.load(id, url);
    const root = registry()[id];
    const ordinary = registry()[child];
    runtime.disposed();
    runIdle();
    assert.equal(registry()[id], root, 'never-opened warming is intentional');
    const handle = bindingFor(id);
    handle[0].conds[0] = { meta: { h: '' } } as TemplateInstance;
    runtime.opened(id, handle);
    handle[0].conds[0] = {} as Comment;
    runtime.disposed();
    runIdle();
    assert.equal(registry()[id], undefined);
    assert.equal(registry()[child], ordinary, 'shared template collection is independent of closing one region');
    assert.ok(Number.parseInt(browser.__webui.inventory ?? '', 16) & 4, 'the ordinary template inventory bit stays available');
  } finally {
    if (saved) Object.defineProperty(globalThis, 'customElements', saved);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('intent prefetches the waiting regions of every owner on the event path once', async () => {
  const id = region('intent-owner');
  const nested = region('intent-owner', 1);
  const demand = region('intent-owner', 2);
  const url = '_webui/packs/intent-owner.0004.json';
  const nestedUrl = '_webui/packs/intent-owner.0005.json';
  serve(url, pack('intent-owner'));
  requests.length = 0;
  const template: TemplateMeta = {
    v: 8,
    h: '',
    c: [lazyCondition(id, 1), lazyCondition(demand, 4)],
    b: [{ h: '', c: [lazyCondition(nested, 1)] }],
    lp: { [id]: url, [nested]: nestedUrl, [demand]: '_webui/packs/intent-owner.0006.json' },
  };
  assert.equal(runtime.blockOwner(template), undefined, 'a component template has no hostless owner');
  runtime.blockOwner(template);
  assert.deepEqual([...documentListeners.keys()], ['pointerover', 'focusin', 'touchstart', 'pointerdown']);
  const hover = (owner: string): Event => ({
    composedPath: () => [{ localName: 'span' }, { localName: owner }, browser],
  }) as unknown as Event;
  documentListeners.get('pointerover')!(hover('other-owner'));
  documentListeners.get('pointerover')!(hover('intent-owner'));
  documentListeners.get('pointerdown')!(hover('intent-owner'));
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(requests, [{ url, priority: 'high' }], 'only rendered blocks arm, demand never does');
});

test('idle and eager triggers prefetch at low priority after startup unless the user saves data', async () => {
  const idleId = region('idle-owner');
  const eagerId = region('eager-owner');
  const idleUrl = '_webui/packs/idle-owner.0007.json';
  const eagerUrl = '_webui/packs/eager-owner.0008.json';
  serve(idleUrl, pack('idle-owner'));
  serve(eagerUrl, pack('eager-owner'));
  requests.length = 0;
  runtime.blockOwner({
    v: 8,
    h: '',
    c: [lazyCondition(idleId, 2), lazyCondition(eagerId, 3)],
    lp: { [idleId]: idleUrl, [eagerId]: eagerUrl },
  } as TemplateMeta);
  assert.equal(requests.length, 0);
  await new Promise(resolve => setTimeout(resolve, 0));
  assert.deepEqual(requests, [{ url: eagerUrl, priority: 'low' }]);
  runIdle();
  assert.deepEqual(requests.at(-1), { url: idleUrl, priority: 'low' });
  await new Promise(resolve => setTimeout(resolve, 0));

  // Show, close, and release the eager region; rendering its block again must not re-pin it.
  const handle = bindingFor(eagerId);
  handle[0].conds[0] = { meta: { h: '' } } as TemplateInstance;
  runtime.opened(eagerId, handle);
  handle[0].conds[0] = {} as Comment;
  runtime.disposed();
  runIdle();
  assert.equal(registry()[eagerId], undefined);
  requests.length = 0;
  runtime.blockOwner({
    v: 8,
    h: '',
    c: [lazyCondition(eagerId, 3)],
    lp: { [eagerId]: eagerUrl },
  } as TemplateMeta);
  await new Promise(resolve => setTimeout(resolve, 0));
  runIdle();
  assert.equal(requests.length, 0);
  assert.equal(registry()[eagerId], undefined, 'speculative prefetch runs once per region');

  Object.defineProperty(navigator, 'connection', { configurable: true, value: { saveData: true } });
  try {
    requests.length = 0;
    const saver = region('saver-owner');
    const saverMore = region('saver-owner', 1);
    runtime.blockOwner({
      v: 8,
      h: '',
      c: [lazyCondition(saver, 2), lazyCondition(saverMore, 3)],
      lp: { [saver]: '_webui/packs/saver-owner.0009.json', [saverMore]: '_webui/packs/saver-owner.0010.json' },
    } as TemplateMeta);
    await new Promise(resolve => setTimeout(resolve, 0));
    runIdle();
    assert.equal(requests.length, 0);
  } finally {
    Reflect.deleteProperty(navigator, 'connection');
  }
});

test('activation loads at high priority, does not retry on $whenRendered, and recovers on explicit reactivation', async () => {
  const id = region('active-owner');
  const url = '_webui/packs/active-owner.0011.json';
  const handle = bindingFor(id);
  const mounted: LazyCondHandle[] = [];
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'active-owner',
    $toggleCond(owner: TemplateInstance, index: number): void {
      const h = runtime.getLazyHandle(owner, index, id);
      if (runtime.resolve(id, 'active-owner', true)) mounted.push(h);
      else runtime.activate(host, h, url);
    },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  requests.length = 0;
  reported.length = 0;
  responses.set(url, () => new Response('unavailable', { status: 503 }));
  try {
    host.$toggleCond(handle[0], handle[1]);
    host.$toggleCond(handle[0], handle[1]);
    await assert.rejects(whenRendered(host), /failed with HTTP 503/);
    assert.deepEqual(mounted, []);
    assert.equal(reported.length, 1, 'the failed activation is reported once');
    assert.match(String(reported[0]), /failed with HTTP 503/);

    // Observing completion never triggers an implicit retry.
    serve(url, pack('active-owner'));
    await whenRendered(host);
    assert.deepEqual(mounted, []);
    assert.deepEqual(requests, [{ url, priority: 'high' }]);

    // Explicit reactivation retries the transient failure and mounts the body.
    host.$toggleCond(handle[0], handle[1]);
    await whenRendered(host);
    assert.deepEqual(mounted, [handle]);
    assert.deepEqual(requests, [{ url, priority: 'high' }, { url, priority: 'high' }]);
    await whenRendered(host);
    assert.equal(mounted.length, 1, 'settled hosts have nothing left to render');
  } finally {
    responses.delete(url);
  }
});

test('concurrent activations skip retry scans until a failure exists', async () => {
  const id = region('many-active');
  const url = '_webui/packs/many-active.json';
  const bindings = Array.from({ length: 32 }, () => bindingFor(id));
  const mounted: LazyCondHandle[] = [];
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'many-active',
    $toggleCond(owner: TemplateInstance, index: number): void {
      mounted.push(runtime.getLazyHandle(owner, index, id));
    },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  const resources = holdResources();
  const values = Map.prototype.values;
  let scanned = 0;
  serve(url, pack('many-active'));
  try {
    Map.prototype.values = function (this: Map<unknown, unknown>) {
      if (this.has(bindings[0])) scanned += this.size;
      return values.call(this);
    };
    try {
      for (const binding of bindings) runtime.activate(host, binding, url);
    } finally {
      Map.prototype.values = values;
    }
    assert.equal(scanned, 0, 'successful activations do not scan their siblings for failures');
    await until(() => registry()[id]);
    for (let i = 0; i < 8; i++) runtime.cancelActivation(host, bindings[i]);
    let completed = false;
    const completion = whenRendered(host).then(() => { completed = true; });
    await tick();
    assert.equal(completed, false);
    resources.release();
    await completion;
    assert.deepEqual(mounted, bindings.slice(8));
    await whenRendered(host);
    assert.equal(mounted.length, 24);
  } finally {
    Map.prototype.values = values;
    resources.release();
    resources.restore();
    for (const binding of bindings) runtime.cancelActivation(host, binding);
    responses.delete(url);
  }
});

test('cancelling one failed region keeps another on the same host explicitly retryable without $whenRendered retries', async () => {
  const id = region('retry-siblings');
  const url = '_webui/packs/retry-siblings.json';
  const first = bindingFor(id);
  const second = bindingFor(id);
  const mounted: LazyCondHandle[] = [];
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'retry-siblings',
    $toggleCond(owner: TemplateInstance, index: number): void {
      const h = runtime.getLazyHandle(owner, index, id);
      if (runtime.resolve(id, 'retry-siblings', true)) mounted.push(h);
      else runtime.activate(host, h, url);
    },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  host.addEventListener('lazyerror', event => { event.preventDefault(); });
  responses.set(url, () => new Response('unavailable', { status: 503 }));
  try {
    runtime.activate(host, first, url);
    runtime.activate(host, second, url);
    await assert.rejects(whenRendered(host), /failed with HTTP 503/);
    await tick();
    runtime.cancelActivation(host, first);
    serve(url, pack('retry-siblings'));
    await whenRendered(host);
    assert.deepEqual(mounted, [], 'whenRendered must not implicitly retry failed siblings');
    host.$toggleCond(second[0], second[1]);
    await whenRendered(host);
    assert.deepEqual(mounted, [second]);
  } finally {
    runtime.cancelActivation(host, first);
    runtime.cancelActivation(host, second);
    responses.delete(url);
  }
});

test('a closed activation ignores a late failure and can retry when reopened', async () => {
  const id = region('cancelled-owner');
  const url = '_webui/packs/cancelled-owner.json';
  const binding = bindingFor(id);
  const response = Promise.withResolvers<Response>();
  responses.set(url, () => response.promise);
  let mounted = 0;
  let errors = 0;
  const reportCount = reported.length;
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'cancelled-owner',
    $toggleCond(): void { mounted++; },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  host.addEventListener('lazyerror', () => { errors++; });
  try {
    runtime.activate(host, binding, url);
    const loading = runtime.load(id, url);
    const rejected = assert.rejects(loading, /cancelled pack failed/);
    let cancelledSettled = false;
    void whenRendered(host).then(() => { cancelledSettled = true; }, () => { cancelledSettled = true; });
    runtime.cancelActivation(host, binding);
    response.reject(new Error('cancelled pack failed'));
    await rejected;
    await tick();
    assert.equal(errors, 0);
    assert.equal(reported.length, reportCount);
    assert.equal(cancelledSettled, false);
    assert.equal(mounted, 0);
    await whenRendered(host);
    assert.equal(mounted, 0, 'observing a closed region must not reactivate it');
    serve(url, pack('cancelled-owner'));
    runtime.activate(host, binding, url);
    await whenRendered(host);
    assert.equal(mounted, 1);
    assert.equal(errors, 0);
    assert.equal(reported.length, reportCount);
  } finally {
    runtime.cancelActivation(host, binding);
    responses.delete(url);
  }
});

test('a cancelled activation does not report a shared failure after reopening', async () => {
  const id = region('reopened-owner');
  const url = '_webui/packs/reopened-owner.0020.json';
  const binding = bindingFor(id);
  const ready = Promise.withResolvers<void>();
  const target = browser as unknown as Window;
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'reopened-owner',
    $toggleCond(): void {},
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  let errors = 0;
  host.addEventListener('lazyerror', event => {
    errors++;
    event.preventDefault();
  });
  target.__webuiPrepareResources = () => ready.promise;
  serve(url, pack('reopened-owner'));
  try {
    runtime.activate(host, binding, url);
    await until(() => registry()[id]);
    runtime.cancelActivation(host, binding);
    runtime.activate(host, binding, url);
    const rejected = assert.rejects(whenRendered(host), /stylesheet readiness failed/);
    ready.reject(new Error('stylesheet readiness failed'));
    await rejected;
    await tick();
    assert.equal(errors, 1, 'only the current activation reports the failure');
  } finally {
    runtime.cancelActivation(host, binding);
    delete target.__webuiPrepareResources;
  }
});

test('a late cancelled activation cannot settle or fail its replacement', async () => {
  const id = region('generation-owner');
  const oldUrl = '_webui/packs/generation-owner.old.json';
  const newUrl = '_webui/packs/generation-owner.new.json';
  const binding = bindingFor(id);
  const old = Promise.withResolvers<Response>();
  const next = Promise.withResolvers<Response>();
  responses.set(oldUrl, () => old.promise);
  responses.set(newUrl, () => next.promise);
  let mounted = 0;
  let errors = 0;
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'generation-owner',
    $toggleCond(): void { mounted++; },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  host.addEventListener('lazyerror', event => {
    errors++;
    event.preventDefault();
  });
  try {
    runtime.activate(host, binding, oldUrl);
    let cancelledSettled = false;
    void whenRendered(host).then(() => { cancelledSettled = true; }, () => { cancelledSettled = true; });
    runtime.cancelActivation(host, binding);
    runtime.activate(host, binding, newUrl);
    let completed = false;
    const waiting = whenRendered(host).then(() => { completed = true; });
    old.reject(new Error('old activation failed'));
    await tick();
    assert.equal(completed, false);
    assert.equal(errors, 0);
    assert.equal(mounted, 0);
    next.resolve(new Response(JSON.stringify(pack('generation-owner')), {
      headers: { 'Content-Type': 'application/json' },
    }));
    await waiting;
    assert.equal(mounted, 1);
    assert.equal(errors, 0);
    assert.equal(cancelledSettled, false);
  } finally {
    runtime.cancelActivation(host, binding);
    responses.delete(oldUrl);
    responses.delete(newUrl);
  }
});

test('a pack that is still installing is joined rather than treated as ready', async () => {
  const id = region('ready-owner');
  const url = '_webui/packs/ready-owner.0015.json';
  serve(url, pack('ready-owner'));
  const resources = holdResources();
  try {
    requests.length = 0;
    const first = runtime.load(id, url);
    await until(() => registry()[id]);
    let joined = false;
    const second = runtime.load(id, url).then(() => { joined = true; });
    await tick();
    assert.equal(joined, false, 'published templates still wait for their resources');
    resources.release();
    await Promise.all([first, second]);
    assert.equal(joined, true);
    assert.equal(requests.length, 1);
  } finally {
    resources.restore();
  }
});

test('resources that fail after a pack publishes keep its region unready until a retry', async () => {
  const id = region('partial-owner');
  const url = '_webui/packs/partial-owner.0017.json';
  serve(url, pack('partial-owner'));
  const target = browser as unknown as Window;
  let prepared = 0;
  target.__webuiPrepareResources = () => (
    ++prepared === 1 ? Promise.reject(new Error('styles failed')) : Promise.resolve()
  );
  try {
    requests.length = 0;
    const inventory = browser.__webui.inventory;
    await assert.rejects(runtime.load(id, url), /styles failed/);
    assert.equal(browser.__webui.inventory, inventory, 'failed readiness cannot acknowledge the pack');
    assert.ok(registry()[id], 'the failed install published its templates');
    assert.equal(runtime.installing(url), true, 'published templates without resources cannot mount');
    await runtime.load(id, url);
    assert.equal(prepared, 2, 'the retry prepares the resources again');
    assert.equal(runtime.installing(url), false);
    assert.equal(requests.length, 2);
  } finally {
    delete target.__webuiPrepareResources;
  }
});

test('a speculative install marks its templates and prepares style roots at low priority', async () => {
  const { speculativeTemplates } = await import('./speculation.js');
  const target = browser as unknown as Window;
  const prepared: [readonly string[], RequestPriority | undefined][] = [];
  target.__webuiPrepareResources = (ids, priority) => { prepared.push([ids, priority]); return undefined; };
  const published: Record<string, TemplateMeta>[] = [];
  const listener = (event: Event): void => {
    published.push((event as CustomEvent<{ templates: Record<string, TemplateMeta> }>).detail.templates);
  };
  browser.addEventListener('webui:templates-registered', listener);
  try {
    const low = region('low-owner');
    const high = region('high-owner');
    serve('_webui/packs/low-owner.0020.json', pack('low-owner'));
    serve('_webui/packs/high-owner.0021.json', pack('high-owner'));
    await runtime.load(low, '_webui/packs/low-owner.0020.json', 'low');
    await runtime.load(high, '_webui/packs/high-owner.0021.json', 'high');
    assert.deepEqual(prepared, [[[low], 'low'], [[high], 'high']]);
    assert.equal(speculativeTemplates.has(published[0][low]), true, 'its stylesheets preload at low priority');
    assert.equal(speculativeTemplates.has(published[1][high]), false, 'activation keeps the default');
  } finally {
    browser.removeEventListener('webui:templates-registered', listener);
    delete target.__webuiPrepareResources;
  }
});

test('registration readiness that fails runs again when the region retries', async () => {
  const id = region('defining-owner');
  const url = '_webui/packs/defining-owner.0018.json';
  serve(url, pack('defining-owner'));
  let registrations = 0;
  const listener = (event: Event): void => {
    const detail = (event as CustomEvent<{
      templates?: Record<string, TemplateMeta>;
      waitUntil?(ready: PromiseLike<unknown>): void;
    }>).detail;
    if (!detail.templates?.[id]) return;
    if (++registrations === 1) detail.waitUntil?.(Promise.reject(new Error('definitions failed')));
  };
  browser.addEventListener('webui:templates-registered', listener);
  try {
    await assert.rejects(runtime.load(id, url), /definitions failed/);
    assert.equal(runtime.installing(url), true);
    await runtime.load(id, url);
    assert.equal(registrations, 2, 'the retry registers the published templates again');
    assert.equal(runtime.installing(url), false);
    assert.ok(registry()[id]);
  } finally {
    browser.removeEventListener('webui:templates-registered', listener);
  }
});

test('a failed install keeps no template that collection releases', async () => {
  const { setFlagsFromString } = await import('node:v8');
  const { runInNewContext } = await import('node:vm');
  setFlagsFromString('--expose-gc');
  const gc = runInNewContext('gc') as () => void;
  const id = region('collected-owner');
  const url = '_webui/packs/collected-owner.0019.json';
  serve(url, pack('collected-owner'));
  const target = browser as unknown as Window;
  target.__webuiPrepareResources = () => Promise.reject(new Error('styles failed'));
  let template: WeakRef<TemplateMeta>;
  try {
    await assert.rejects(runtime.load(id, url), /styles failed/);
    template = new WeakRef(registry()[id]);
    // Template collection deletes registry entries nothing retains.
    delete registry()[id];
  } finally {
    delete target.__webuiPrepareResources;
  }
  // A WeakRef keeps its target alive until the job that created it ends.
  await tick();
  gc();
  assert.equal(template.deref(), undefined, 'the failed install must not pin its templates');
  assert.equal(runtime.installing(url), true, 'the region still retries');
});

test('the element waits for a closed region condition and never mounts into a disposed owner', async () => {
  const { TemplateElement } = await import('./template-element.js');
  const id = region('glue-owner');
  const url = '_webui/packs/glue-owner.0012.json';
  serve(url, pack('glue-owner'));
  let open = false;
  const host = Object.assign(Object.create(TemplateElement.prototype) as object, {
    localName: 'glue-owner',
    isConnected: true,
    $meta: { v: 8, h: '', lp: { [id]: url } } as TemplateMeta,
  }) as import('./lazy-runtime.js').LazyHost & {
    $meta?: TemplateMeta;
    $whenRendered(): Promise<void>;
  };
  const handle = bindingFor(id);
  handle[0].meta.c = [[[() => open, []], id, [0, 0]]];
  requests.length = 0;
  host.$toggleCond(handle[0], 0);
  assert.equal(requests.length, 0, 'a false condition loads nothing');
  open = true;
  host.$toggleCond(handle[0], 0);
  // Dispose owner slots while pack is in flight.
  handle[0].conds.length = 0;
  await whenRendered(host);
  assert.deepEqual(requests, [{ url, priority: 'high' }]);
  assert.equal(handle[0].conds[0], undefined, 'the disposed owner stays unmounted');
  assert.ok(registry()[id], 'the pack stays available for the next activation');
  assert.equal(typeof host.$whenRendered, 'function');
  assert.equal(typeof (host as { $prefetch?: unknown }).$prefetch, 'function');
});

test('the element joins an installing pack instead of mounting before its resources', async () => {
  const { TemplateElement } = await import('./template-element.js');
  const id = region('join-owner');
  const url = '_webui/packs/join-owner.0016.json';
  serve(url, pack('join-owner'));
  const resources = holdResources();
  try {
    const host = Object.assign(Object.create(TemplateElement.prototype) as object, {
      localName: 'join-owner',
      isConnected: true,
      $meta: { v: 8, h: '', lp: { [id]: url } } as TemplateMeta,
    }) as unknown as import('./lazy-runtime.js').LazyHost;
    // Dispose owners after activation starts so they never mount once resources settle.
    const first = bindingFor(id);
    const second = bindingFor(id);
    requests.length = 0;
    host.$toggleCond(first[0], 0);
    first[0].conds.length = 0;
    await until(() => registry()[id]);
    host.$toggleCond(second[0], 0);
    second[0].conds.length = 0;
    let settled = false;
    const done = whenRendered(host).then(() => { settled = true; });
    await tick();
    assert.equal(settled, false, 'the second activation waits for the same install');
    resources.release();
    await done;
    assert.deepEqual(requests, [{ url, priority: 'high' }]);
    assert.equal(second[0].conds[0], undefined);
  } finally {
    resources.restore();
  }
});

test('disconnecting >32 hosts still cancels an in-flight lazy activation at the microtask checkpoint while preserving same-turn reconnect', async () => {
  const { TemplateElement } = await import('./template-element.js');
  const id = region('bulk-disconnect-lazy');
  const url = '_webui/packs/bulk-disconnect-lazy.json';
  const deferred = Promise.withResolvers<Response>();
  responses.set(url, () => deferred.promise);

  const origScheduler = Object.getOwnPropertyDescriptor(globalThis, 'scheduler');
  const bgTasks: VoidFunction[] = [];
  Object.defineProperty(globalThis, 'scheduler', {
    configurable: true,
    writable: true,
    value: { postTask(cb: VoidFunction) { bgTasks.push(cb); return Promise.resolve(); } },
  });

  const makeHost = (withLazy: boolean) => {
    const owner: TemplateInstance = {
      meta: { h: '', c: withLazy ? [[[() => true, []], id, [0, 0]]] : undefined },
      container: null, nodes: [], targets: [],
      conds: withLazy ? [{ parentNode: {} } as unknown as Comment] : [],
      repeats: [],
    };
    const host = Object.assign(Object.create(TemplateElement.prototype) as object, {
      localName: 'bulk-disconnect-lazy',
      isConnected: true,
      $root: owner,
      $hydrated: true,
      $ready: true,
      $meta: { v: 8, h: '', lp: { [id]: url } } as TemplateMeta,
    }) as unknown as import('./lazy-runtime.js').LazyHost & {
      isConnected: boolean;
      $root: TemplateInstance | null;
      connectedCallback(): void;
      disconnectedCallback(): void;
    };
    return { host, owner };
  };

  let errors = 0;
  const { host: detachedLazy, owner: detachedOwner } = makeHost(true);
  const { host: movedLazy, owner: movedOwner } = makeHost(true);
  // EventTarget dispatchEvent stub so lazyerror would be observable if fired.
  const attachErrorSpy = (h: object) => {
    Object.assign(h, {
      dispatchEvent(ev: Event) {
        if (ev.type === 'lazyerror') errors++;
        return false;
      },
    });
  };
  attachErrorSpy(detachedLazy);
  attachErrorSpy(movedLazy);

  try {
    // Start in-flight lazy activations on both hosts.
    detachedLazy.$toggleCond(detachedOwner, 0);
    movedLazy.$toggleCond(movedOwner, 0);

    // Disconnect 35 plain hosts first so both lazy hosts sit past the 32-element sync teardown batch.
    for (let i = 0; i < 35; i++) {
      const { host } = makeHost(false);
      host.isConnected = false;
      host.disconnectedCallback();
    }
    detachedLazy.isConnected = false;
    detachedLazy.disconnectedCallback();

    // Disconnect and immediately reconnect movedLazy in the same synchronous turn.
    movedLazy.isConnected = false;
    movedLazy.disconnectedCallback();
    movedLazy.isConnected = true;
    movedLazy.connectedCallback();

    // Flush microtasks ONLY (do NOT run background postTask callbacks yet!).
    await Promise.resolve();
    await Promise.resolve();
    assert.ok(bgTasks.length > 0, 'bulk disconnect yielded remaining hosts to background postTask');
    assert.equal(detachedLazy.$root, null, 'detached host with pending lazy activation must destroy at microtask checkpoint');
    assert.notEqual(movedLazy.$root, null, 'same-turn reconnected lazy host must remain mounted');

    // Reject the in-flight pack before background teardown runs: detachedLazy must not fire lazyerror,
    // while movedLazy (still connected) reports it once.
    deferred.reject(new Error('late pack failure'));
    await tick();
    assert.equal(errors, 1, 'only the still-connected host receives lazyerror; detached host was cancelled at microtask');
  } finally {
    // Drain background tasks so module queue stays empty for subsequent tests.
    while (bgTasks.length) bgTasks.shift()!();
    runtime.cancelActivation(movedLazy, runtime.findLazyHandle(movedOwner, 0));
    responses.delete(url);
    if (origScheduler) Object.defineProperty(globalThis, 'scheduler', origScheduler);
    else Reflect.deleteProperty(globalThis, 'scheduler');
  }
});

test('ancestor whenRendered never retries failed descendant lazy regions or amplifies terminal failures', async () => {
  const id = region('ancestor-storm');
  const url = '_webui/packs/ancestor-storm.404.json';
  const handle = bindingFor(id);
  let lazyErrors = 0;
  const child = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'ancestor-storm',
    parentNode: null as unknown,
    contains(other: unknown) { return other === child; },
    getRootNode() { return ancestor; },
    $toggleCond(owner: TemplateInstance, index: number): void {
      runtime.activate(child, runtime.getLazyHandle(owner, index, id), url);
    },
  }) as unknown as import('./lazy-runtime.js').LazyHost & { parentNode: unknown };
  const ancestor = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'page-shell',
    parentNode: null,
    contains(other: unknown) { return other === ancestor || other === child; },
    getRootNode() { return ancestor; },
  }) as unknown as Element;
  child.parentNode = ancestor;
  child.addEventListener('lazyerror', () => { lazyErrors++; });

  requests.length = 0;
  reported.length = 0;
  child.$toggleCond(handle[0], handle[1]);
  await assert.rejects(whenRendered(ancestor), /failed with HTTP 404/);
  assert.equal(requests.length, 1);
  assert.equal(lazyErrors, 1);
  assert.equal(reported.length, 1);

  // Repeated ancestor and host completion waits must not fetch or re-report.
  await whenRendered(ancestor);
  await whenRendered(ancestor);
  await whenRendered(child);
  assert.equal(requests.length, 1, 'ancestor whenRendered must never refetch');
  assert.equal(lazyErrors, 1, 'ancestor whenRendered must never re-dispatch lazyerror');
  assert.equal(reported.length, 1, 'ancestor whenRendered must never re-invoke reportError');

  // Re-evaluating the still-true condition does not refetch, re-report, or reject completion.
  child.$toggleCond(handle[0], handle[1]);
  await whenRendered(ancestor);
  assert.equal(requests.length, 1);
  assert.equal(lazyErrors, 1);
  assert.equal(reported.length, 1);

  // Explicit close and reopen after a terminal 404 rejects completion without refetching or re-reporting.
  runtime.cancelActivation(child, handle);
  child.$toggleCond(handle[0], handle[1]);
  await assert.rejects(whenRendered(child), /failed with HTTP 404/);
  assert.equal(requests.length, 1, 'terminal 404 must not refetch on reopen');
  assert.equal(lazyErrors, 1, 'terminal 404 must not re-dispatch lazyerror on reopen');
  assert.equal(reported.length, 1, 'terminal 404 must not re-invoke reportError on reopen');
});

test('silent terminal prefetch caches the error and first activation reports it once without refetching', async () => {
  const id = region('prefetch-terminal');
  const url = '_webui/packs/prefetch-terminal.410.json';
  const handle = bindingFor(id);
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'prefetch-terminal',
    $toggleCond(): void {},
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  let lazyErrors = 0;
  host.addEventListener('lazyerror', () => { lazyErrors++; });
  responses.set(url, () => new Response('gone', { status: 410 }));
  try {
    requests.length = 0;
    reported.length = 0;
    runtime.warmTemplatePack(id, url);
    await tick();
    runtime.warmTemplatePack(id, url);
    await tick();
    assert.equal(requests.length, 1, 'terminal 410 prefetch is cached and not refetched');
    assert.equal(lazyErrors, 0, 'prefetch failures remain silent');
    assert.equal(reported.length, 0);

    runtime.activate(host, handle, url);
    await assert.rejects(whenRendered(host), /failed with HTTP 410/);
    assert.equal(requests.length, 1, 'activation reuses cached terminal failure without refetching');
    assert.equal(lazyErrors, 1, 'first activation reports the terminal failure once');
    assert.equal(reported.length, 1);

    runtime.cancelActivation(host, handle);
    runtime.activate(host, handle, url);
    await assert.rejects(whenRendered(host), /failed with HTTP 410/);
    assert.equal(requests.length, 1);
    assert.equal(lazyErrors, 1, 'subsequent activation does not re-report terminal failure');
    assert.equal(reported.length, 1);
  } finally {
    responses.delete(url);
  }
});

test('two owners sharing a terminal pack failure each receive lazyerror once while global reportError fires at most once', async () => {
  const id = region('shared-terminal');
  const url = '_webui/packs/shared-terminal.404.json';
  const makeHost = () => {
    const host = Object.assign(new EventTarget(), {
      isConnected: true,
      localName: 'shared-terminal',
      contains(other: unknown) { return other === host; },
      getRootNode() { return host; },
      $toggleCond(): void {},
    }) as unknown as import('./lazy-runtime.js').LazyHost;
    return host;
  };

  // Case 1: two owners both handle and cancel lazyerror so each can reset its own state.
  const first = makeHost();
  const second = makeHost();
  const firstHandle = bindingFor(id);
  const secondHandle = bindingFor(id);
  const handled = { first: 0, second: 0 };
  first.addEventListener('lazyerror', event => { event.preventDefault(); handled.first++; });
  second.addEventListener('lazyerror', event => { event.preventDefault(); handled.second++; });

  requests.length = 0;
  reported.length = 0;
  runtime.activate(first, firstHandle, url);
  runtime.activate(second, secondHandle, url);
  await Promise.all([
    assert.rejects(whenRendered(first), /failed with HTTP 404/),
    assert.rejects(whenRendered(second), /failed with HTTP 404/),
  ]);
  assert.equal(requests.length, 1, 'shared terminal failure fetches once');
  assert.deepEqual(handled, { first: 1, second: 1 }, 'each active owner receives lazyerror once');
  assert.equal(reported.length, 0, 'canceled lazyerror listeners suppress global reportError');

  // Reopening an already-notified owner does not re-dispatch lazyerror or refetch.
  runtime.cancelActivation(first, firstHandle);
  runtime.activate(first, firstHandle, url);
  await assert.rejects(whenRendered(first), /failed with HTTP 404/);
  assert.equal(requests.length, 1);
  assert.deepEqual(handled, { first: 1, second: 1 });
  assert.equal(reported.length, 0);

  // Case 2: two uncanceled owners sharing the same terminal failure still each observe lazyerror,
  // while global reportError() fires only once across the document.
  const uncanceledA = makeHost();
  const uncanceledB = makeHost();
  const seen = { a: 0, b: 0 };
  uncanceledA.addEventListener('lazyerror', () => { seen.a++; });
  uncanceledB.addEventListener('lazyerror', () => { seen.b++; });
  runtime.activate(uncanceledA, bindingFor(id), url);
  runtime.activate(uncanceledB, bindingFor(id), url);
  await Promise.all([
    assert.rejects(whenRendered(uncanceledA), /failed with HTTP 404/),
    assert.rejects(whenRendered(uncanceledB), /failed with HTTP 404/),
  ]);
  assert.equal(requests.length, 1);
  assert.deepEqual(seen, { a: 1, b: 1 }, 'each uncanceled owner receives lazyerror once');
  assert.equal(reported.length, 1, 'global reportError fires at most once across owners');
});

test('SSR-open lazy region lease times out independently of a stalled script loader', async (t) => {
  const { addScripts } = await import('./lazy-scripts.js');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const prevCE = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  Object.defineProperty(globalThis, 'customElements', {
    configurable: true,
    writable: true,
    value: { get: () => undefined },
  });
  const id = region('stalled-lazy-lease');
  const tag = `stalled-lease-el-${Date.now()}`;
  const deferred = Promise.withResolvers<void>();
  addScripts({ [id]: [tag] }, { [tag]: () => deferred.promise });

  let released = 0;
  const webui = browser.__webui as Record<string, unknown>;
  const prevState = webui.state;
  const prevRb = webui._rb;
  webui.state = { big: 'payload' };
  webui._rb = () => {
    released++;
    delete webui.state;
  };
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'stalled-lazy-lease',
    $toggleCond(): void {},
  }) as unknown as import('./lazy-runtime.js').LazyHost;

  try {
    runtime.hydrated(host, id);
    assert.equal(webui._sl, 1, 'SSR-open lazy region acquires SSR state lease');

    t.mock.timers.tick(15_000);
    assert.equal(webui._sl, undefined, 'safety timeout releases _sl even if script promise never settles');
    assert.equal(webui.state, undefined);
    assert.equal(released, 1);

    // Later script settlement must be a safe no-op for the already-released lease.
    deferred.resolve();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(webui._sl, undefined);
    assert.equal(released, 1);
  } finally {
    t.mock.timers.reset();
    webui.state = prevState;
    webui._rb = prevRb;
    delete webui._sl;
    if (prevCE) Object.defineProperty(globalThis, 'customElements', prevCE);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('overlapping SSR-open lazy activations each get an independent 15s state lease', async (t) => {
  const { addScripts } = await import('./lazy-scripts.js');
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const prevCE = Object.getOwnPropertyDescriptor(globalThis, 'customElements');
  Object.defineProperty(globalThis, 'customElements', {
    configurable: true,
    writable: true,
    value: { get: () => undefined },
  });
  const firstId = region('independent-lease-a');
  const secondId = region('independent-lease-b');
  const tagA = `ind-lease-a-${Date.now()}`;
  const tagB = `ind-lease-b-${Date.now()}`;
  const defA = Promise.withResolvers<void>();
  const defB = Promise.withResolvers<void>();
  addScripts({ [firstId]: [tagA], [secondId]: [tagB] }, {
    [tagA]: () => defA.promise,
    [tagB]: () => defB.promise,
  });

  let released = 0;
  const webui = browser.__webui as Record<string, unknown>;
  const prevState = webui.state;
  const prevRb = webui._rb;
  webui.state = { shared: true };
  webui._rb = () => {
    released++;
    delete webui.state;
  };
  const makeHost = (name: string) => Object.assign(new EventTarget(), {
    isConnected: true,
    localName: name,
    $toggleCond(): void {},
  }) as unknown as import('./lazy-runtime.js').LazyHost;

  try {
    runtime.hydrated(makeHost('ind-a'), firstId);
    assert.equal(webui._sl, 1);

    // Second region starts 14s later -> gets its own full 15s deadline (t = 29s).
    t.mock.timers.tick(14_000);
    runtime.hydrated(makeHost('ind-b'), secondId);
    assert.equal(webui._sl, 2);

    // At t = 15s, first lease expires, but second lease still holds state!
    t.mock.timers.tick(1_000);
    assert.equal(webui._sl, 1);
    assert.notEqual(webui.state, undefined);
    assert.equal(released, 0);

    // At t = 29s, second lease expires and releases state cleanly.
    t.mock.timers.tick(14_000);
    assert.equal(webui._sl, undefined);
    assert.equal(webui.state, undefined);
    assert.equal(released, 1);

    defA.resolve();
    defB.resolve();
    await Promise.resolve();
    await Promise.resolve();
  } finally {
    t.mock.timers.reset();
    webui.state = prevState;
    webui._rb = prevRb;
    delete webui._sl;
    if (prevCE) Object.defineProperty(globalThis, 'customElements', prevCE);
    else Reflect.deleteProperty(globalThis, 'customElements');
  }
});

test('structured lazyerror and lazyload events report transient failure, recovery, and terminal status', async () => {
  const id = region('events-owner');
  const url = '_webui/packs/events-owner.json';
  const handle = bindingFor(id);
  const errors: import('./lazy-runtime.js').LazyErrorDetail[] = [];
  const loadsSeen: import('./lazy-runtime.js').LazyLoadDetail[] = [];
  const host = Object.assign(new EventTarget(), {
    isConnected: true,
    localName: 'events-owner',
    $toggleCond(owner: TemplateInstance, index: number): void {
      const h = runtime.getLazyHandle(owner, index, id);
      if (!runtime.resolve(id, 'events-owner', true)) runtime.activate(host, h, url);
      else {
        owner.conds[index] = { meta: { h: '' } } as TemplateInstance;
        runtime.opened(id, h, host, url);
      }
    },
  }) as unknown as import('./lazy-runtime.js').LazyHost;
  host.addEventListener('lazyerror', ev => {
    ev.preventDefault();
    errors.push((ev as CustomEvent<import('./lazy-runtime.js').LazyErrorDetail>).detail);
  });
  host.addEventListener('lazyload', ev => {
    loadsSeen.push((ev as CustomEvent<import('./lazy-runtime.js').LazyLoadDetail>).detail);
  });

  responses.set(url, () => new Response('unavailable', { status: 503 }));
  try {
    host.$toggleCond(handle[0], handle[1]);
    await assert.rejects(whenRendered(host), /failed with HTTP 503/);
    assert.equal(errors.length, 1);
    assert.equal(errors[0].region, id);
    assert.equal(errors[0].url, url);
    assert.equal(errors[0].transient, true);
    assert.equal(loadsSeen.length, 0);

    serve(url, pack('events-owner'));
    // Close and reopen before retry: cancelActivation must preserve failed history so recovery reports recovered: true.
    runtime.cancelActivation(host, handle);
    host.$toggleCond(handle[0], handle[1]);
    await whenRendered(host);
    assert.deepEqual<unknown>(loadsSeen, [{ region: id, url, recovered: true }]);
  } finally {
    responses.delete(url);
  }

  // Intermediate settle while region stays in pending (e.g. two-phase Shadow Link style wait) must NOT emit premature/duplicate lazyload.
  const twoPhaseId = region('events-two-phase');
  const twoPhaseUrl = '_webui/packs/events-two-phase.json';
  serve(twoPhaseUrl, pack('events-two-phase'));
  loadsSeen.length = 0;
  let togglePhase = 0;
  const styleReady = Promise.withResolvers<void>();
  try {
    const twoPhaseHandle = bindingFor(twoPhaseId);
    const twoPhaseHost = Object.assign(new EventTarget(), {
      isConnected: true,
      localName: 'events-two-phase',
      $toggleCond(owner: TemplateInstance, index: number): void {
        if (++togglePhase === 1) {
          // Simulate Shadow Link two-phase activate(..., prepare) re-queuing the handle while styles load.
          runtime.activate(
            twoPhaseHost,
            runtime.getLazyHandle(owner, index, twoPhaseId),
            twoPhaseUrl,
            undefined,
            () => styleReady.promise,
          );
        } else {
          owner.conds[index] = { meta: { h: '' } } as TemplateInstance;
          runtime.opened(twoPhaseId, runtime.getLazyHandle(owner, index, twoPhaseId), twoPhaseHost, twoPhaseUrl);
        }
      },
    }) as unknown as import('./lazy-runtime.js').LazyHost;
    twoPhaseHost.addEventListener('lazyload', ev => {
      loadsSeen.push((ev as CustomEvent<import('./lazy-runtime.js').LazyLoadDetail>).detail);
    });
    runtime.activate(twoPhaseHost, twoPhaseHandle, twoPhaseUrl);
    await until(() => togglePhase === 1);
    await tick();
    assert.equal(loadsSeen.length, 0, 'lazyload must wait until pending Shadow Link stylesheet wait completes');
    styleReady.resolve();
    await whenRendered(twoPhaseHost);
    assert.deepEqual<unknown>(loadsSeen, [{ region: twoPhaseId, url: twoPhaseUrl, recovered: false }]);
  } finally {
    responses.delete(twoPhaseUrl);
  }

  // Fresh region succeeding on first try reports recovered: false; terminal 404 reports transient: false.
  const cleanId = region('events-clean');
  const cleanUrl = '_webui/packs/events-clean.json';
  serve(cleanUrl, pack('events-clean'));
  loadsSeen.length = 0;
  try {
    const cleanHandle = bindingFor(cleanId);
    const cleanHost = Object.assign(new EventTarget(), {
      isConnected: true,
      localName: 'events-clean',
      $toggleCond(owner: TemplateInstance, index: number): void {
        owner.conds[index] = { meta: { h: '' } } as TemplateInstance;
        runtime.opened(cleanId, cleanHandle, cleanHost, cleanUrl);
      },
    }) as unknown as import('./lazy-runtime.js').LazyHost;
    cleanHost.addEventListener('lazyload', ev => {
      loadsSeen.push((ev as CustomEvent<import('./lazy-runtime.js').LazyLoadDetail>).detail);
    });
    runtime.activate(cleanHost, cleanHandle, cleanUrl);
    await whenRendered(cleanHost);
    assert.deepEqual<unknown>(loadsSeen, [{ region: cleanId, url: cleanUrl, recovered: false }]);

    // If the condition turns false before completion so $toggleCond leaves the comment anchor unmounted,
    // lazyload must NOT dispatch and prior recovery history must stay intact!
    const unmountedId = region('events-unmounted');
    const unmountedUrl = '_webui/packs/events-unmounted.json';
    const unmountedHandle = bindingFor(unmountedId);
    let allowMount = false;
    const unmountedHost = Object.assign(new EventTarget(), {
      isConnected: true,
      localName: 'events-unmounted',
      $toggleCond(owner: TemplateInstance, index: number): void {
        if (allowMount) {
          owner.conds[index] = { meta: { h: '' } } as TemplateInstance;
          runtime.opened(unmountedId, unmountedHandle, unmountedHost, unmountedUrl);
        }
      },
    }) as unknown as import('./lazy-runtime.js').LazyHost;
    unmountedHost.addEventListener('lazyerror', ev => { ev.preventDefault(); });
    loadsSeen.length = 0;
    unmountedHost.addEventListener('lazyload', ev => {
      loadsSeen.push((ev as CustomEvent<import('./lazy-runtime.js').LazyLoadDetail>).detail);
    });
    responses.set(unmountedUrl, () => new Response('unavailable', { status: 503 }));
    runtime.activate(unmountedHost, unmountedHandle, unmountedUrl);
    await assert.rejects(whenRendered(unmountedHost), /failed with HTTP 503/);
    serve(unmountedUrl, pack('events-unmounted'));
    runtime.activate(unmountedHost, unmountedHandle, unmountedUrl);
    await whenRendered(unmountedHost);
    assert.deepEqual(loadsSeen, [], 'lazyload must not dispatch when $toggleCond did not mount');
    allowMount = true;
    delete registry()[unmountedId];
    runtime.activate(unmountedHost, unmountedHandle, unmountedUrl);
    await whenRendered(unmountedHost);
    assert.deepEqual<unknown>(loadsSeen, [{ region: unmountedId, url: unmountedUrl, recovered: true }]);
    responses.delete(unmountedUrl);
  } finally {
    responses.delete(cleanUrl);
  }
});
