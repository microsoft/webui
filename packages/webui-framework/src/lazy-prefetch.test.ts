// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { after, beforeEach, test } from 'node:test';
import type { CondSlot, TemplateEventListener, TemplateInstance } from './element/types.js';
import type { CompiledConditionalMeta, CompiledEventArgs, LazyTrigger, TemplateBlockMeta, TemplateMeta } from './template-types.js';

const restore: [string, PropertyDescriptor | undefined][] = [];

function setGlobal(name: string, value: unknown): void {
  restore.push([name, Object.getOwnPropertyDescriptor(globalThis, name)]);
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
}

type Listener = (event: Event) => void;

const requests: { url: string; priority?: string }[] = [];
const idleCallbacks: (() => void)[] = [];
const reported: unknown[] = [];
const loaded: string[] = [];
const listeners = new Map<string, Set<{ listener: Listener; once: boolean }>>();
const page = {
  readyState: 'complete' as DocumentReadyState,
  prerendering: false,
  activeElement: null as unknown,
  querySelector: () => null,
  getElementById: () => null,
  addEventListener(type: string, listener: Listener, options?: { once?: boolean }): void {
    let set = listeners.get(type);
    if (!set) listeners.set(type, set = new Set());
    set.add({ listener, once: options?.once === true });
  },
};
const browser = Object.assign(new EventTarget(), {
  __webui: { inventory: '' } as NonNullable<Window['__webui']>,
});
setGlobal('HTMLElement', class extends EventTarget {});
setGlobal('window', browser);
setGlobal('document', page);
setGlobal('customElements', { get: (): undefined => undefined });
// Default responses are transient failures (HTTP 503): speculative failures stay silent.
let defaultStatus = 503;
setGlobal('fetch', async (url: string, init?: { priority?: string }): Promise<Response> => {
  requests.push({ url, priority: init?.priority });
  return new Response('unavailable', { status: defaultStatus });
});
setGlobal('requestIdleCallback', (callback: () => void): number => idleCallbacks.push(callback));
setGlobal('reportError', (error: unknown): void => { reported.push(error); });

after(() => {
  for (const [name, descriptor] of restore.reverse()) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else Reflect.deleteProperty(globalThis, name);
  }
});

/** Dispatch a document event to its listeners, dropping `once` listeners. */
function fire(type: string, event = new Event(type)): void {
  const set = listeners.get(type);
  if (!set) return;
  for (const entry of [...set]) {
    if (entry.once) set.delete(entry);
    entry.listener(event);
  }
}

function region(owner: string, ordinal = 0): string {
  return `${owner}::lazy:@${ordinal}`;
}

function pack(owner: string, ordinal = 0): string {
  return `_webui/packs/${owner}.${ordinal}.json`;
}

function condition(id: string, trigger: LazyTrigger, paths: number[] = [0]): CompiledConditionalMeta {
  return [[[0], paths], id, [0, 0], trigger];
}

/** A component template with lazy regions in its root block. */
function owner(tag: string, regions: [ordinal: number, trigger: LazyTrigger, paths?: string[]][]): TemplateMeta {
  const lp: Record<string, string> = {};
  const p: string[] = [];
  const intern = (path: string): number => {
    const idx = p.indexOf(path);
    if (idx >= 0) return idx;
    p.push(path);
    return p.length - 1;
  };
  for (const [ordinal] of regions) lp[region(tag, ordinal)] = pack(tag, ordinal);
  return {
    v: 8,
    h: '',
    c: regions.map(([ordinal, trigger, paths = ['open']]) =>
      condition(region(tag, ordinal), trigger, paths.map(intern))),
    p,
    lp,
  };
}

const tick = (): Promise<void> => new Promise(resolve => setTimeout(resolve, 0));

function runIdle(): void {
  for (const callback of idleCallbacks.splice(0)) callback();
}

const { registerGeneratedLazyScripts } = await import('./lazy-entry.js');
const runtime = await import('./lazy-runtime.js');
const { WebUIElement } = await import('./element.js');

interface Component extends EventTarget {
  $meta?: TemplateMeta;
  $prefetch(path?: string): void;
  $toggleCond(owner: TemplateInstance, index: number): void;
}

function component(tag: string, meta: TemplateMeta): Component {
  const Host = class extends WebUIElement {};
  const host = new Host() as unknown as Component;
  Object.defineProperty(host, 'localName', { value: tag });
  host.$meta = meta;
  return host;
}

beforeEach(() => {
  requests.length = 0;
  reported.length = 0;
  page.readyState = 'complete';
  page.prerendering = false;
  page.activeElement = null;
});

test('eager and idle prefetch always use low priority', async () => {
  page.readyState = 'interactive';
  runtime.blockOwner(owner('early-owner', [[0, 3], [1, 2]]));
  await tick();
  assert.deepEqual(requests, [{ url: pack('early-owner', 0), priority: 'low' }]);
  runIdle();
  assert.equal(requests.length, 1, 'idle prefetch waits for the window load event');
  browser.dispatchEvent(new Event('load'));
  page.readyState = 'complete';
  runIdle();
  assert.deepEqual(requests.at(-1), { url: pack('early-owner', 1), priority: 'low' });
  await tick();
  assert.deepEqual(reported, [], 'speculative failures are silent');
});

test('intent prefetch stays low until the window has loaded', async () => {
  const hover = (tag: string): Event => ({
    composedPath: () => [{ localName: 'button' }, { localName: tag }],
  }) as unknown as Event;
  page.readyState = 'interactive';
  runtime.blockOwner(owner('intent-early', [[0, 1]]));
  fire('pointerover', hover('intent-early'));
  assert.deepEqual(requests, [{ url: pack('intent-early'), priority: 'low' }]);
  page.readyState = 'complete';
  runtime.blockOwner(owner('intent-late', [[0, 1]]));
  fire('pointerover', hover('intent-late'));
  assert.deepEqual(requests.at(-1), { url: pack('intent-late'), priority: 'high' });
});

test('$prefetch() covers every region of the template, including demand, at load-aware priority', async () => {
  const meta = owner('prefetch-all', [[0, 4], [1, 1], [2, 2]]);
  meta.b = [{ h: '', c: [condition(region('prefetch-all', 3), 4)] }];
  meta.lp = { ...meta.lp, [region('prefetch-all', 3)]: pack('prefetch-all', 3) };
  const host = component('prefetch-all', meta);
  page.readyState = 'interactive';
  host.$prefetch();
  assert.deepEqual(requests.map(request => request.url), [0, 1, 2, 3].map(ordinal => pack('prefetch-all', ordinal)));
  assert.ok(requests.every(request => request.priority === 'low'), 'before load');
  await tick();
  requests.length = 0;
  page.readyState = 'complete';
  host.$prefetch();
  assert.equal(requests.length, 4);
  assert.ok(requests.every(request => request.priority === 'high'), 'after load');
  await tick();
});

test('$prefetch(path) selects regions whose condition reads that path or a path below it', async () => {
  const host = component('prefetch-path', owner('prefetch-path', [
    [0, 4, ['settings.open']],
    [1, 4, ['settingsOpen']],
    [2, 2, ['settings']],
    [3, 1, ['user', 'settings.theme.dark']],
  ]));
  host.$prefetch('settings');
  assert.deepEqual(requests.map(request => request.url), [0, 2, 3].map(ordinal => pack('prefetch-path', ordinal)));
  await tick();
  requests.length = 0;
  host.$prefetch('settings.open');
  assert.deepEqual(requests.map(request => request.url), [pack('prefetch-path', 0)]);
  await tick();
  requests.length = 0;
  host.$prefetch('missing');
  assert.deepEqual(requests, []);

  // Terminal 404 prefetch failures stay silent and are not refetched on subsequent $prefetch calls.
  defaultStatus = 404;
  try {
    const dead = component('prefetch-dead', owner('prefetch-dead', [[0, 4, ['open']]]));
    requests.length = 0;
    dead.$prefetch('open');
    await tick();
    dead.$prefetch('open');
    await tick();
    assert.equal(requests.length, 1, 'terminal 404 prefetch must not refetch');
    assert.deepEqual(reported, []);
  } finally {
    defaultStatus = 503;
  }
});

test('a compiled event binding passes its string literal to $prefetch', () => {
  const host = component('prefetch-event', owner('prefetch-event', [[0, 4, ['settingsOpen']], [1, 4, ['other']]]));
  const button = new class extends EventTarget {
    nodeType = 1;
  };
  const instance: TemplateInstance = { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] };
  (host as unknown as {
    $finalize(instance: TemplateInstance, meta: TemplateMeta, elements: readonly unknown[]): void;
  }).$finalize(instance, {
    v: 8,
    h: '<button></button>',
    eg: [
      ['pointerenter', [['$prefetch', [['s', 'settingsOpen']], 1]]],
      ['focus', [['$prefetch', [['s', 'settingsOpen']], 1]]],
    ],
  }, [undefined, button]);
  button.dispatchEvent(new Event('pointerenter'));
  assert.deepEqual(requests, [{ url: pack('prefetch-event', 0), priority: 'high' }]);
  const listeners = instance.listeners as TemplateEventListener[];
  assert.equal(listeners.length, 2);
  assert.equal(listeners[0].handleEvent, listeners[1].handleEvent, 'Dispatch code is shared, not a per-event closure');
  assert.equal(instance.refs, undefined, 'Listener records replace per-event removal closures');
  (host as unknown as { $disposeInstance(instance: TemplateInstance, removeNodes: boolean): void })
    .$disposeInstance(instance, false);
  assert.equal(listeners.length, 0);
  requests.length = 0;
  button.dispatchEvent(new Event('focus'));
  button.dispatchEvent(new Event('pointerenter'));
  assert.deepEqual(requests, [], 'Retained root DOM no longer calls disposed event handlers');
});

test('shared direct dispatch preserves its owner and zero through five arguments', () => {
  const calls: unknown[][] = [];
  const receivers: unknown[] = [];
  const host = Object.assign(component('dispatch-width', owner('dispatch-width', [])), {
    capture(this: unknown, ...args: unknown[]): void {
      receivers.push(this);
      calls.push(args);
    },
  });
  const button = new class extends EventTarget { nodeType = 1; };
  const interactive = host as unknown as {
    $finalize(instance: TemplateInstance, meta: TemplateMeta, elements: readonly unknown[]): void;
    $disposeInstance(instance: TemplateInstance, removeNodes: boolean): void;
  };
  for (let count = 0; count <= 5; count++) {
    const args: CompiledEventArgs = Array.from({ length: count }, (_, index) => ['n', index]);
    const instance: TemplateInstance = { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] };
    interactive.$finalize(instance, {
      v: 8, h: '', eg: [['click', [['capture', args, 1]]]],
    }, [undefined, button]);
    button.dispatchEvent(new Event('click'));
    assert.equal(receivers[count], host);
    assert.deepEqual(calls[count], Array.from({ length: count }, (_, index) => index));
    interactive.$disposeInstance(instance, false);
  }
  assert.equal(calls.length, 6);
});

test('single direct event listener stores inline without wrapping in an array and disposes cleanly', () => {
  let clicks = 0;
  const host = Object.assign(component('single-listener', owner('single-listener', [])), {
    onClick() { clicks++; },
  });
  const button = new class extends EventTarget { nodeType = 1; };
  const instance: TemplateInstance = { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [], repeats: [] };
  const interactive = host as unknown as {
    $finalize(inst: TemplateInstance, meta: TemplateMeta, elements: readonly unknown[]): void;
    $disposeInstance(inst: TemplateInstance, removeNodes: boolean): void;
  };
  interactive.$finalize(instance, {
    v: 8, h: '<button></button>', eg: [['click', [['onClick', [], 1]]]],
  }, [undefined, button]);

  assert.equal(Array.isArray(instance.listeners), false, 'single listener must be stored inline, not wrapped in an array');
  assert.ok(instance.listeners && !Array.isArray(instance.listeners));
  button.dispatchEvent(new Event('click'));
  assert.equal(clicks, 1);

  interactive.$disposeInstance(instance, false);
  assert.equal(instance.listeners, undefined);
  button.dispatchEvent(new Event('click'));
  assert.equal(clicks, 1, 'disposed inline listener must no longer fire');
});

test('ordinary numeric conditionals never allocate a LazyCondHandle', () => {
  const host = component('ordinary-cond', owner('ordinary-cond', []));
  const inst: TemplateInstance = {
    meta: { h: '', c: [[[() => false, []], 0, [0, 0]]] },
    container: null,
    nodes: [],
    targets: [],
    conds: [{ nodeType: 8, data: '' } as unknown as Comment],
    repeats: [],
  };
  host.$toggleCond(inst, 0);
  assert.equal(runtime.findLazyHandle(inst, 0), undefined, 'ordinary numeric <if> must never allocate a lazy handle');
});

test('only removable views retain closure-free ref cleanup, including hostless fragment roots', () => {
  const host = component('ref-lifetime', owner('ref-lifetime', []));
  const node = { nodeType: 1 } as unknown as Node;
  const interactive = host as unknown as {
    ref?: Node;
    $finalize(instance: TemplateInstance, meta: TemplateBlockMeta, elements: readonly Node[]): void;
    $disposeInstance(instance: TemplateInstance, removeNodes: boolean): void;
  };
  const wire = (meta: TemplateBlockMeta): TemplateInstance => {
    const instance = { meta, container: null, nodes: [], targets: [], conds: [], repeats: [] } as TemplateInstance;
    interactive.$finalize(instance, meta, [node, node]);
    assert.equal(interactive.ref, node);
    return instance;
  };
  const root: TemplateMeta = { v: 8, h: '', rf: [['ref', 1]] };
  assert.equal(wire(root).refs, undefined, 'Component roots retain their DOM on destroy');
  for (const meta of [{ h: '', rf: root.rf }, { ...root, f: region('ref-lifetime') }]) {
    const retained = wire(meta);
    assert.deepEqual(retained.refs, ['ref', node]);
    interactive.$disposeInstance(retained, false);
    assert.equal(interactive.ref, node, 'Retained DOM keeps its refs');

    const replaced = wire(meta);
    const replacement = { nodeType: 1 } as unknown as Node;
    interactive.ref = replacement;
    interactive.$disposeInstance(replaced, true);
    assert.equal(interactive.ref, replacement, 'Disposing an older view cannot clear a newer ref');

    const removed = wire(meta);
    interactive.$disposeInstance(removed, true);
    assert.equal(interactive.ref, undefined);
  }
});

test('speculative loads wait for prerendering to end while activation does not', async () => {
  page.prerendering = true;
  runtime.blockOwner(owner('prerender-owner', [[0, 3], [1, 2], [2, 1]]));
  const host = component('prerender-owner', owner('prerender-owner', [[3, 4]]));
  await tick();
  runIdle();
  fire('pointerover', {
    composedPath: () => [{ localName: 'prerender-owner' }],
  } as unknown as Event);
  host.$prefetch();
  assert.equal(requests.length, 0, 'nothing speculative loads while prerendering');

  const ownerInst = openOwner(region('prerender-owner', 4));
  host.$meta!.lp = { ...host.$meta!.lp, [region('prerender-owner', 4)]: pack('prerender-owner', 4) };
  page.readyState = 'interactive';
  host.$toggleCond(ownerInst, 0);
  assert.deepEqual(requests, [{ url: pack('prerender-owner', 4), priority: 'high' }], 'activation never waits');

  page.prerendering = false;
  page.readyState = 'complete';
  fire('prerenderingchange');
  assert.deepEqual(requests.slice(1).sort((a, b) => a.url.localeCompare(b.url)), [
    { url: pack('prerender-owner', 0), priority: 'low' },
    { url: pack('prerender-owner', 1), priority: 'low' },
    { url: pack('prerender-owner', 2), priority: 'high' },
    { url: pack('prerender-owner', 3), priority: 'high' },
  ]);
  await tick();
  assert.equal(reported.length, 1, 'only the failed activation is reported');
});

test('pack requests resolve against the runtime asset base while the raw path stays the key', async () => {
  const site = page as typeof page & { baseURI?: string };
  site.baseURI = 'https://site.example/news/';
  browser.__webui.assetBase = 'https://cdn.example/assets/';
  try {
    const host = component('asset-owner', owner('asset-owner', [[0, 4]]));
    host.$prefetch();
    host.$prefetch();
    assert.deepEqual(requests, [{ url: 'https://cdn.example/assets/_webui/packs/asset-owner.0.json', priority: 'high' }]);
    assert.equal(runtime.installing(pack('asset-owner')), true, 'the compiled path keys the shared load');
    await tick();
  } finally {
    delete site.baseURI;
    delete browser.__webui.assetBase;
  }
});

test('every prefetch trigger starts the region scripts with its pack', async () => {
  const tags = ['eager', 'idle', 'intent', 'demand'];
  for (let i = 0; i < tags.length; i++) {
    registerGeneratedLazyScripts({
      [region('scripted-owner', i)]: [`scripted-${tags[i]}`],
    }, {
        [`scripted-${tags[i]}`]: () => { loaded.push(tags[i]); return Promise.reject(new Error('offline')); },
    });
  }
  runtime.blockOwner(owner('scripted-owner', [[0, 3], [1, 2], [2, 1], [3, 4]]));
  await tick();
  assert.deepEqual(loaded, ['eager']);
  runIdle();
  assert.deepEqual(loaded, ['eager', 'idle']);
  fire('pointerover', { composedPath: () => [{ localName: 'scripted-owner' }] } as unknown as Event);
  assert.deepEqual(loaded, ['eager', 'idle', 'intent']);
  component('scripted-owner', owner('scripted-owner', [[3, 4]])).$prefetch();
  assert.deepEqual(loaded, ['eager', 'idle', 'intent', 'demand']);
  await tick();
  assert.equal(requests.length, 4, 'each pack loads beside its scripts');
  assert.deepEqual(reported, [], 'speculative script failures are silent');
});

/** A closed, live owner instance whose conditional slot 0 holds a lazy region. */
function openOwner(id: string): TemplateInstance {
  return {
    meta: { h: '', c: [[[() => true, []], id, [0, 0]]] },
    container: null,
    nodes: [],
    targets: [],
    conds: [{ parentNode: {} } as unknown as Comment] as CondSlot[],
    repeats: [],
  };
}

test('speculative loads before the window loads import region scripts only once it has', async () => {
  const imported: string[] = [];
  registerGeneratedLazyScripts({
    [region('deferred-owner', 0)]: ['deferred-eager'],
    [region('deferred-owner', 1)]: ['deferred-intent'],
  }, {
    'deferred-eager': async () => { imported.push('eager'); },
    'deferred-intent': async () => { imported.push('intent'); },
  });
  page.readyState = 'interactive';
  runtime.blockOwner(owner('deferred-owner', [[0, 3], [1, 1]]));
  await tick();
  fire('pointerover', { composedPath: () => [{ localName: 'deferred-owner' }] } as unknown as Event);
  assert.deepEqual(requests, [
    { url: pack('deferred-owner', 0), priority: 'low' },
    { url: pack('deferred-owner', 1), priority: 'low' },
  ], 'packs load at once');
  assert.deepEqual(imported, [], 'a bundler import takes no priority, so scripts wait');
  page.readyState = 'complete';
  browser.dispatchEvent(new Event('load'));
  assert.deepEqual(imported, ['eager', 'intent']);
  await tick();
});

test('after the window loads, every load of a region preloads its link stylesheets beside the pack', async () => {
  const preloads: [readonly string[], RequestPriority | undefined][] = [];
  const target = browser as unknown as Window;
  target.__webuiPreloadStyles = (hrefs, priority) => { preloads.push([hrefs, priority]); return undefined; };
  try {
    const meta = owner('styled-owner', [[0, 3], [1, 1], [2, 4]]);
    meta.lc = {
      [region('styled-owner', 0)]: ['eager.css'],
      [region('styled-owner', 1)]: ['intent.css', 'shared.css'],
      [region('styled-owner', 2)]: ['demand.css'],
    };
    runtime.blockOwner(meta);
    await tick();
    fire('pointerover', { composedPath: () => [{ localName: 'styled-owner' }] } as unknown as Event);
    assert.deepEqual(preloads, [[['eager.css'], 'low'], [['intent.css', 'shared.css'], 'high']]);

    // Activation, through the element, uses the template that names the region.
    const host = component('styled-owner', meta);
    host.$toggleCond(openOwner(region('styled-owner', 2)), 0);
    assert.deepEqual(preloads.at(-1), [['demand.css'], 'high']);

    component('plain-owner', owner('plain-owner', [[0, 4]])).$prefetch();
    assert.equal(preloads.length, 3, 'a region without stylesheet paths preloads none');
    assert.equal(requests.length, 4);
    await tick();
  } finally {
    delete target.__webuiPreloadStyles;
  }
});

test('focus that predates the runtime prefetches its owner once the loaded page is idle', async () => {
  // Autofocus put focus on an input in <app-search>'s shadow root, which sits
  // in <app-shell>'s shadow root, before the runtime listened for focus.
  const input = { closest: () => null, shadowRoot: null };
  const search = { closest: (tag: string) => (tag === 'app-search' ? search : null), shadowRoot: { activeElement: input } };
  page.activeElement = { closest: () => null, shadowRoot: { activeElement: search } };
  const searched = (): typeof requests => requests.filter(request => request.url.includes('app-search'));
  page.readyState = 'interactive';
  runtime.blockOwner(owner('app-search', [[0, 1]]));
  runtime.blockOwner(owner('app-other', [[0, 1]]));
  runIdle();
  assert.equal(requests.length, 0, 'focus is no gesture, so startup loads nothing');
  // Another region of the focused owner arms before the window loads.
  runtime.blockOwner(owner('app-search', [[1, 1]]));
  page.readyState = 'complete';
  browser.dispatchEvent(new Event('load'));
  assert.deepEqual(searched(), [], 'the prefetch waits for the loaded page to idle');

  page.prerendering = true;
  runIdle();
  assert.deepEqual(searched(), [], 'it waits for prerendering like any speculative load');
  page.prerendering = false;
  fire('prerenderingchange');
  assert.deepEqual(searched(), [
    { url: pack('app-search', 0), priority: 'low' },
    { url: pack('app-search', 1), priority: 'low' },
  ]);
  assert.equal(requests.some(request => request.url.includes('app-other')), false, 'other owners still wait for intent');
  fire('pointerover', { composedPath: () => [{ localName: 'app-search' }] } as unknown as Event);
  assert.equal(searched().length, 2, 'the owner no longer waits for intent');
  await tick();
  assert.deepEqual(reported, []);
});

test('a real gesture during startup prefetches a focused owner at once', async () => {
  const typed = { closest: (tag: string) => (tag === 'app-typed' ? typed : null), shadowRoot: null };
  page.activeElement = typed;
  page.readyState = 'interactive';
  runtime.blockOwner(owner('app-typed', [[0, 1]]));
  assert.equal(requests.length, 0);
  fire('focusin', { composedPath: () => [{ localName: 'input' }, { localName: 'app-typed' }] } as unknown as Event);
  assert.deepEqual(requests, [{ url: pack('app-typed'), priority: 'low' }], 'before load, at low priority');
  page.readyState = 'complete';
  browser.dispatchEvent(new Event('load'));
  runIdle();
  assert.equal(requests.filter(request => request.url === pack('app-typed')).length, 1, 'nothing is left to prefetch at idle');
  await tick();
  assert.deepEqual(reported, []);
});

test('warmTemplatePack warms a lazy region at low priority while respecting Save-Data, resident scripts, and released regions', async () => {
  const preloads: [readonly string[], RequestPriority | undefined][] = [];
  const target = browser as unknown as Window;
  target.__webuiPreloadStyles = (hrefs, priority) => { preloads.push([hrefs, priority]); return undefined; };
  try {
    runtime.warmTemplatePack(region('route-warm', 0), pack('route-warm', 0), ['eager-route.css']);
    runtime.warmTemplatePack(region('route-warm', 1), pack('route-warm', 1), ['idle-route.css']);
    assert.deepEqual(requests, [
      { url: pack('route-warm', 0), priority: 'low' },
      { url: pack('route-warm', 1), priority: 'low' },
    ]);
    assert.deepEqual(preloads, [
      [['eager-route.css'], 'low'],
      [['idle-route.css'], 'low'],
    ]);
    await tick();

    // Respect saveData, matching arm() and specs/client-delivery.md.
    const origNav = Object.getOwnPropertyDescriptor(globalThis, 'navigator');
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      value: { connection: { saveData: true } },
    });
    try {
      runtime.warmTemplatePack(region('route-warm-save', 0), pack('route-warm-save', 0));
      runtime.warmTemplatePack(region('route-warm-save', 1), pack('route-warm-save', 1));
      assert.deepEqual(
        requests.filter(r => r.url.includes('route-warm-save')),
        [],
        'Save-Data must suppress speculative warming',
      );
      await tick();
    } finally {
      if (origNav) Object.defineProperty(globalThis, 'navigator', origNav);
      else Reflect.deleteProperty(globalThis, 'navigator');
    }

    // Resident regions skip refetching the pack while still warming unloaded scripts.
    const residentId = region('route-warm-resident', 0);
    let residentScriptLoads = 0;
    registerGeneratedLazyScripts(
      { [residentId]: ['warm-resident-child'] },
      { 'warm-resident-child': async () => { residentScriptLoads++; } },
    );
    (browser.__webui.templates ??= {})[residentId] = { v: 8, f: residentId, o: 'route-warm-resident', h: '' };
    runtime.warmTemplatePack(residentId, pack('route-warm-resident', 0));
    await tick();
    assert.equal(residentScriptLoads, 1, 'resident region should still warm unloaded generated scripts');
    assert.deepEqual(
      requests.filter(r => r.url.includes('route-warm-resident')),
      [],
      'resident region must not refetch its pack JSON',
    );

    // Released regions are skipped rather than revived or refetched.
    const releasedId = region('route-warm-released', 0);
    const releasedRequests: string[] = [];
    const origFetch = globalThis.fetch;
    globalThis.fetch = (async (url: string) => {
      releasedRequests.push(url);
      return new Response(JSON.stringify({
        type: 'webui-pack',
        version: 1,
        fragment: releasedId,
        templates: { [releasedId]: { v: 8, f: releasedId, o: 'route-warm-released', h: '' } },
      }), { status: 200, headers: { 'content-type': 'application/json' } });
    }) as typeof fetch;
    try {
      await runtime.load(releasedId, pack('route-warm-released', 0), 'high');
      const inst = { meta: { h: '' }, container: null, nodes: [], targets: [], conds: [{ meta: { h: '' } } as TemplateInstance], repeats: [] } as TemplateInstance;
      const handle = runtime.getLazyHandle(inst, 0, releasedId);
      runtime.opened(releasedId, handle);
      inst.conds[0] = {} as Comment;
      runtime.disposed();
      runIdle();
      releasedRequests.length = 0;
      runtime.warmTemplatePack(releasedId, pack('route-warm-released', 0));
      await tick();
      assert.deepEqual(releasedRequests, [], 'released region must not be refetched');
      assert.equal(
        browser.__webui.templates?.[releasedId],
        undefined,
        'released region must not be revived by warmTemplatePack',
      );
    } finally {
      globalThis.fetch = origFetch;
    }
  } finally {
    delete target.__webuiPreloadStyles;
  }
});
