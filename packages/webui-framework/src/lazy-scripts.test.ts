// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { getEventListeners } from 'node:events';
import { after, test } from 'node:test';
import type { CondSlot, TemplateInstance } from './element/types.js';
import type { TemplateBlockMeta, TemplateMeta } from './template-types.js';

const restore: [string, PropertyDescriptor | undefined][] = [];

function setGlobal(name: string, value: unknown): void {
  restore.push([name, Object.getOwnPropertyDescriptor(globalThis, name)]);
  Object.defineProperty(globalThis, name, { configurable: true, writable: true, value });
}

const requests: { url: string; priority?: string }[] = [];
const responses = new Map<string, PromiseWithResolvers<Response>>();
const idleCallbacks: (() => void)[] = [];
const reported: unknown[] = [];
const defined = new Map<string, unknown>();
const page = {
  readyState: 'complete',
  prerendering: false,
  querySelector: () => null,
  getElementById: () => null,
  addEventListener(): void {},
};
const browser = Object.assign(new EventTarget(), {
  __webui: { inventory: '' } as NonNullable<Window['__webui']>,
});
setGlobal('HTMLElement', class extends EventTarget {
  contains(other: unknown): boolean { return other === this; }
  getRootNode(): this { return this; }
});
setGlobal('window', browser);
setGlobal('document', page);
setGlobal('customElements', {
  get: (tag: string) => defined.get(tag),
  define(tag: string, ctor: unknown): void { defined.set(tag, ctor); },
});
setGlobal('fetch', (url: string, init?: { priority?: string }): Promise<Response> => {
  requests.push({ url, priority: init?.priority });
  return response(url).promise;
});
setGlobal('requestIdleCallback', (callback: () => void): number => idleCallbacks.push(callback));
setGlobal('reportError', (error: unknown): void => { reported.push(error); });

after(() => {
  for (const [name, descriptor] of restore.reverse()) {
    if (descriptor) Object.defineProperty(globalThis, name, descriptor);
    else Reflect.deleteProperty(globalThis, name);
  }
});

function response(url: string): PromiseWithResolvers<Response> {
  let pending = responses.get(url);
  if (!pending) responses.set(url, pending = Promise.withResolvers<Response>());
  return pending;
}

function region(ordinal: number): string {
  return `test-shell::lazy:@${ordinal}`;
}

function template(id: string): TemplateMeta {
  return { v: 8, f: id, o: 'test-shell', e: 1, h: '<p></p>' };
}

/** Answer a pack request with the region's template. */
function serve(id: string, url: string): void {
  response(url).resolve(new Response(JSON.stringify({
    type: 'webui-pack',
    version: 1,
    fragment: id,
    inventory: '',
    styleInventory: '',
    required: [id],
    bits: {},
    templates: { [id]: template(id) },
  })));
}

/** A loader whose module defines its tag when the test releases it. */
function deferredLoader(tag: string): { load(): Promise<unknown>; calls: number; release(): void; fail(error: Error): void } {
  let pending = Promise.withResolvers<void>();
  const loader = {
    calls: 0,
    load(): Promise<unknown> {
      loader.calls++;
      return pending.promise.then(() => { defined.set(tag, class {}); });
    },
    release(): void { pending.resolve(); },
    fail(error: Error): void {
      pending.reject(error);
      pending = Promise.withResolvers<void>();
    },
  };
  return loader;
}

const tick = (): Promise<void> => new Promise(resolve => setTimeout(resolve, 0));

const contract = await import('./lazy-contract.js');
const { TemplateElement } = await import('./template-element.js');
// Stand-ins for the core: a toggle records which custom elements were defined
// when a body mounted, and a component mount hydrates the given bodies or runs
// nested mounts.
const mounts: { region: unknown; defined: string[] }[] = [];
const core = TemplateElement.prototype as unknown as Record<string, unknown>;
core.$toggleCond = function (owner: TemplateInstance, index: number): void {
  mounts.push({ region: owner.meta.c?.[index]?.[1], defined: [...defined.keys()] });
  owner.conds[index] = { meta: { h: '' } } as TemplateInstance;
};
core.$mount = function (...steps: (TemplateMeta | (() => void))[]): void {
  for (const step of steps) {
    if (typeof step === 'function') step();
    else contract.lazyBlockOwner(step);
  }
};
const { registerGeneratedLazyScripts: registerLazyScripts } = await import('./lazy-entry.js');
const scripts = await import('./lazy-scripts.js');

function registerGeneratedLazyScripts(regions: Readonly<Record<string, Readonly<Record<string, () => Promise<unknown>>>>>): void {
  for (const [region, loaders] of Object.entries(regions)) {
    registerLazyScripts({ [region]: Object.keys(loaders) }, loaders);
  }
}

interface Shell extends EventTarget {
  $meta?: TemplateMeta;
  $toggleCond(owner: TemplateInstance, index: number): void;
  $mount(...steps: (TemplateMeta | (() => void))[]): void;
  $changeStructure(): void;
  $whenRendered(): Promise<void>;
  $prefetch(path?: string): void;
}

function markMounted(host: Shell, tag: string): void {
  Object.defineProperties(host, {
    localName: { value: tag },
    isConnected: { value: true },
    $hydrated: { value: true, writable: true },
    $root: { value: {}, writable: true },
  });
}

/** A component host whose template names the packs of the given regions. */
function shell(packs: Record<string, string>): Shell {
  const Owner = class extends TemplateElement {};
  const host = new Owner() as unknown as Shell;
  markMounted(host, 'test-shell');
  host.$meta = { v: 8, h: '', lp: packs };
  return host;
}

/** A component host with the given tag. */
function ownerHost(tag: string): Shell {
  const Owner = class extends TemplateElement {};
  const host = new Owner() as unknown as Shell;
  markMounted(host, tag);
  return host;
}

/** A closed region owner instance whose conditional slot 0 targets `id`. */
function binding(id: string, open = true): TemplateInstance {
  return {
    meta: { h: '', c: [[[() => open, []], id, [0, 0]]] },
    container: null,
    nodes: [],
    targets: [],
    conds: [{ parentNode: {}, getRootNode: () => undefined } as unknown as Comment] as CondSlot[],
    repeats: [],
  };
}

test('a declaration does not bypass an application loader that is still preparing resources', async () => {
  const ready = Promise.withResolvers<void>();
  const id = region(104);
  let calls = 0;
  registerLazyScripts({ [id]: ['preparing-card'] }, {
    'preparing-card': async () => {
      calls++;
      defined.set('preparing-card', class {});
      await ready.promise;
    },
  });
  let settled = false;
  const first = scripts.loadScripts(id);
  const second = scripts.loadScripts(id);
  assert.ok(first);
  assert.ok(second);
  void second.then(() => { settled = true; });
  await tick();
  assert.equal(settled, false);
  assert.equal(calls, 1);
  ready.resolve();
  await Promise.all([first, second]);
  assert.equal(scripts.loadScripts(id), undefined, 'settled promises need not remain cached');
});

test('generated dependencies load each undefined custom element once across regions', async () => {
  const a = deferredLoader('merge-a');
  const b = deferredLoader('merge-b');
  const c = deferredLoader('merge-c');
  let duplicate = 0;
  defined.set('merge-defined', class {});
  registerGeneratedLazyScripts({
    [region(90)]: {
      'merge-a': a.load,
      'merge-b': b.load,
      'merge-defined': () => Promise.reject(new Error('already defined')),
    },
    [region(91)]: { 'merge-b': () => { duplicate++; return Promise.resolve(); }, 'merge-c': c.load },
  });
  const first = scripts.loadScripts(region(90));
  const second = scripts.loadScripts(region(91));
  assert.ok(first && second);
  assert.deepEqual([a.calls, b.calls, c.calls, duplicate], [1, 1, 1, 0], 'a tag in flight loads once across regions');
  a.release();
  b.release();
  c.fail(new Error('chunk failed'));
  await first;
  await assert.rejects(second, /chunk failed/);
  assert.equal(scripts.loadScripts(region(90)), undefined, 'loaded regions have nothing left to load');
  const retry = scripts.loadScripts(region(91));
  assert.equal(c.calls, 2, 'a failed loader is forgotten so the next request retries it');
  c.release();
  await retry;
  assert.equal(scripts.loadScripts(region(91)), undefined);
});

test('activation loads the pack and scripts in parallel and mounts only after both', async () => {
  const id = region(0);
  const url = '_webui/packs/test-shell.0000.json';
  const panel = deferredLoader('shell-panel');
  registerGeneratedLazyScripts({ [id]: { 'shell-panel': panel.load } });
  const host = shell({ [id]: url });
  const c = binding(id);
  requests.length = 0;
  mounts.length = 0;
  host.$toggleCond(c, 0);
  assert.deepEqual(requests, [{ url, priority: 'high' }]);
  assert.equal(panel.calls, 1, 'scripts start with the pack request');
  let settled = false;
  const done = host.$whenRendered().then(() => { settled = true; });
  serve(id, url);
  await tick();
  assert.ok(browser.__webui.templates?.[id], 'the pack installed');
  assert.equal(mounts.length, 0, 'the body waits for its custom elements');
  assert.equal(settled, false, '$whenRendered() waits for scripts');
  panel.release();
  await done;
  assert.equal(mounts.length, 1);
  assert.ok(mounts[0].defined.includes('shell-panel'), 'custom elements are defined before the body mounts');
});

test('a mount waits for its pack even when its scripts arrive first', async () => {
  const id = region(1);
  const url = '_webui/packs/test-shell.0001.json';
  const card = deferredLoader('shell-card');
  registerGeneratedLazyScripts({ [id]: { 'shell-card': card.load } });
  const host = shell({ [id]: url });
  mounts.length = 0;
  host.$toggleCond(binding(id), 0);
  card.release();
  await tick();
  assert.equal(mounts.length, 0, 'scripts alone do not mount the body');
  serve(id, url);
  await host.$whenRendered();
  assert.equal(mounts.length, 1);
});

test('a failed script rejects $whenRendered, raises lazyerror, does not retry on $whenRendered, and explicit reactivation loads only the scripts', async () => {
  const id = region(2);
  const url = '_webui/packs/test-shell.0002.json';
  const chart = deferredLoader('shell-chart');
  registerGeneratedLazyScripts({ [id]: { 'shell-chart': chart.load } });
  const host = shell({ [id]: url });
  const events: CustomEvent<{ error: unknown }>[] = [];
  host.addEventListener('lazyerror', event => { events.push(event as CustomEvent<{ error: unknown }>); });
  const unhandled: unknown[] = [];
  const onUnhandled = (reason: unknown): void => { unhandled.push(reason); };
  process.on('unhandledRejection', onUnhandled);
  try {
    requests.length = 0;
    mounts.length = 0;
    reported.length = 0;
    const c = binding(id);
    host.$toggleCond(c, 0);
    serve(id, url);
    const failure = new Error('chunk failed');
    chart.fail(failure);
    await tick();
    await tick();
    assert.deepEqual(unhandled, [], 'internal failures are never unhandled rejections');
    assert.equal(events.length, 1);
    assert.equal(events[0].detail.error, failure);
    assert.deepEqual([events[0].bubbles, events[0].composed, events[0].cancelable], [true, true, true]);
    assert.deepEqual(reported, [failure], 'an unhandled lazyerror is reported');

    // Observing completion never implicitly retries failed scripts.
    await host.$whenRendered();
    assert.equal(chart.calls, 1, '$whenRendered() must not implicitly retry failed scripts');
    assert.equal(events.length, 1);
    assert.equal(reported.length, 1);

    // A component that presents the error itself cancels the report; explicit reactivation retries.
    host.addEventListener('lazyerror', event => event.preventDefault());
    host.$toggleCond(c, 0);
    assert.equal(chart.calls, 2, 'explicit reactivation retries the transient script failure');
    const retry = host.$whenRendered();
    chart.fail(new Error('chunk failed again'));
    await assert.rejects(retry, /chunk failed again/);
    assert.equal(events.length, 2);
    assert.equal(reported.length, 1, 'a cancelled lazyerror is not reported');

    host.$toggleCond(c, 0);
    const retried = host.$whenRendered();
    assert.equal(chart.calls, 3);
    chart.release();
    await retried;
    assert.equal(mounts.length, 1);
    assert.deepEqual(requests, [{ url, priority: 'high' }], 'the installed pack is not requested again');
    await tick();
    assert.deepEqual(unhandled, []);
  } finally {
    process.off('unhandledRejection', onUnhandled);
  }
});

test('reportError falls back to console.error', async () => {
  const id = region(3);
  const url = '_webui/packs/test-shell.0003.json';
  const host = shell({ [id]: url });
  const logged: unknown[] = [];
  const previousError = console.error;
  setGlobal('reportError', undefined);
  console.error = (...args: unknown[]) => { logged.push(args[0]); };
  try {
    host.$toggleCond(binding(id), 0);
    response(url).resolve(new Response('unavailable', { status: 503 }));
    await tick();
    assert.equal(logged.length, 1);
    assert.match(String(logged[0]), /failed with HTTP 503/);
  } finally {
    console.error = previousError;
    setGlobal('reportError', (error: unknown): void => { reported.push(error); });
  }
});

test('a body that hydrates open loads its scripts at once, even while prerendering', async () => {
  const id = region(4);
  const url = '_webui/packs/test-shell.0004.json';
  browser.__webui.templates![id] = template(id);
  const menu = deferredLoader('shell-menu');
  registerGeneratedLazyScripts({ [id]: { 'shell-menu': menu.load } });
  const host = shell({ [id]: url });
  page.prerendering = true;
  try {
    host.$mount(template(id));
  } finally {
    page.prerendering = false;
  }
  assert.equal(menu.calls, 1, 'hydration starts the scripts at activation priority');

  // Reopening before the scripts arrive must not insert undefined elements.
  requests.length = 0;
  mounts.length = 0;
  host.$toggleCond(binding(id), 0);
  await tick();
  assert.equal(mounts.length, 0);
  assert.deepEqual(requests, [], 'the body templates are already present');
  let settled = false;
  const done = host.$whenRendered().then(() => { settled = true; });
  await tick();
  assert.equal(settled, false, '$whenRendered() waits for the hydrated body scripts');
  menu.release();
  await done;
  assert.equal(mounts.length, 1);
  assert.ok(mounts[0].defined.includes('shell-menu'));
  assert.equal(menu.calls, 1);
});

test('hydrated body script failures raise lazyerror once and are not retried by $whenRendered()', async () => {
  const id = region(5);
  browser.__webui.templates![id] = template(id);
  const toast = deferredLoader('shell-toast');
  registerGeneratedLazyScripts({ [id]: { 'shell-toast': toast.load } });
  const host = shell({ [id]: '_webui/packs/test-shell.0005.json' });
  const ancestor = ownerHost('page-shell');
  Object.defineProperty(ancestor, 'contains', { value: (other: unknown) => other === ancestor || other === host });
  Object.defineProperty(host, 'parentNode', { value: ancestor });
  const errors: unknown[] = [];
  host.addEventListener('lazyerror', event => {
    errors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  reported.length = 0;
  host.$mount(template(id));
  const failure = new Error('toast chunk failed');
  toast.fail(failure);
  await tick();
  assert.deepEqual(errors, [failure]);
  assert.deepEqual(reported, [failure]);

  // Neither the host nor an ancestor $whenRendered() retries or re-reports the failed SSR hydration load.
  await host.$whenRendered();
  await ancestor.$whenRendered();
  await ancestor.$whenRendered();
  assert.equal(toast.calls, 1, 'failed hydrated body must not stay wedged in a retryable failure state');
  assert.equal(errors.length, 1);
  assert.equal(reported.length, 1);

  // Explicit reactivation after a transient failure still retries and succeeds.
  host.$toggleCond(binding(id), 0);
  const retried = host.$whenRendered();
  assert.equal(toast.calls, 2);
  toast.release();
  await retried;
  assert.ok(defined.has('shell-toast'));
});

test('hydrated bodies belong to the host that is mounting them, also across nested mounts', async () => {
  const outerId = region(6);
  const innerId = region(7);
  const strayId = region(8);
  for (const id of [outerId, innerId, strayId]) browser.__webui.templates![id] = template(id);
  const outer = deferredLoader('shell-outer');
  const inner = deferredLoader('shell-inner');
  const stray = deferredLoader('shell-stray');
  registerGeneratedLazyScripts({
    [outerId]: { 'shell-outer': outer.load },
    [innerId]: { 'shell-inner': inner.load },
    [strayId]: { 'shell-stray': stray.load },
  });
  const parent = shell({});
  const child = shell({});
  const failures = new Map<EventTarget, unknown[]>([[parent, []], [child, []]]);
  for (const host of [parent, child]) {
    host.addEventListener('lazyerror', event => {
      failures.get(host)!.push((event as CustomEvent<{ error: Error }>).detail.error.message);
      event.preventDefault();
    });
  }
  parent.$mount(() => child.$mount(template(innerId)), template(outerId));
  assert.throws(() => parent.$mount(() => { throw new Error('mount failed'); }), /mount failed/);
  contract.lazyBlockOwner(template(strayId));
  assert.deepEqual([outer.calls, inner.calls, stray.calls], [1, 1, 0], 'only mounting hosts start body scripts');
  outer.fail(new Error('outer failed'));
  inner.fail(new Error('inner failed'));
  await tick();
  assert.deepEqual(failures.get(parent), ['outer failed']);
  assert.deepEqual(failures.get(child), ['inner failed']);
});

test('an owner host hears intent that the shadow tree around it keeps from the document', async () => {
  // A move between two elements of one shadow tree stops the event path before
  // that tree's host. An owner nested in the tree is on the path when the move enters it.
  const id = 'tree-owner::lazy:@0';
  const url = '_webui/packs/tree-owner.0000.json';
  const meta: TemplateMeta = { v: 8, h: '', c: [[[[0], [0]], id, [0, 0], 1]], p: ['open'], lp: { [id]: url } };
  const owner = ownerHost('tree-owner');
  const sibling = ownerHost('tree-sibling');
  sibling.$mount({ v: 8, h: '' });
  owner.$mount(meta);
  owner.$mount(meta);
  assert.equal(getEventListeners(sibling, 'pointerover').length, 0, 'a host without waiting intent regions is not watched');
  for (const type of ['pointerover', 'focusin', 'touchstart', 'pointerdown']) {
    assert.equal(getEventListeners(owner, type).length, 1, `one ${type} listener across mounts`);
  }
  requests.length = 0;
  owner.dispatchEvent(new Event('pointerover'));
  assert.deepEqual(requests, [{ url, priority: 'high' }]);
  owner.dispatchEvent(new Event('focusin'));
  assert.equal(requests.length, 1, 'once prefetched, the owner listeners find nothing to do');
  serve(id, url);
  await tick();
  const later = ownerHost('tree-owner');
  later.$mount(meta);
  assert.equal(getEventListeners(later, 'pointerover').length, 0, 'an owner mounted after the install is not watched');
});

test('an owner host hears intent for a region that a block reveals after the owner mounted', () => {
  const id = 'reveal-owner::lazy:@0';
  const url = '_webui/packs/reveal-owner.0000.json';
  const block: TemplateBlockMeta = { h: '', c: [[[[0], [0]], id, [0, 0], 1]] };
  const meta: TemplateMeta = { v: 8, h: '', b: [block], p: ['open'], lp: { [id]: url } };
  const owner = ownerHost('reveal-owner');
  owner.$mount(meta);
  assert.equal(getEventListeners(owner, 'pointerover').length, 0, 'the closed block arms nothing');
  // A conditional or repeat renders the block later, which arms its region,
  // and then reports the structural change.
  contract.lazyBlockOwner(block);
  owner.$changeStructure();
  owner.$changeStructure();
  for (const type of ['pointerover', 'focusin', 'touchstart', 'pointerdown']) {
    assert.equal(getEventListeners(owner, type).length, 1, `one ${type} listener across structural changes`);
  }
  requests.length = 0;
  owner.dispatchEvent(new Event('pointerover'));
  assert.deepEqual(requests, [{ url, priority: 'high' }]);
});

test('development warns once about lazy-only tags that a static import defined at startup', async () => {
  const warnings: string[] = [];
  const previousWarn = console.warn;
  console.warn = (...args: unknown[]) => { warnings.push(String(args[0])); };
  try {
    defined.set('startup-chart', class {});
    defined.set('startup-menu', class {});
    registerGeneratedLazyScripts({
      [region(20)]: { 'startup-chart': () => Promise.resolve() },
      [region(21)]: { 'startup-menu': () => Promise.resolve() },
    });
    assert.equal(scripts.loadScripts(region(21)), undefined, 'a defined tag needs no load');
    for (const callback of idleCallbacks.splice(0)) callback();
    assert.equal(warnings.filter(message => message.includes('startup-')).length, 1);
    assert.match(warnings.find(message => message.includes('startup-'))!, /<startup-chart> is only used inside lazy regions but was defined at startup; remove its static import/);
    registerGeneratedLazyScripts({ [region(22)]: { 'startup-chart': () => Promise.resolve() } });
    for (const callback of idleCallbacks.splice(0)) callback();
    assert.equal(warnings.filter(message => message.includes('startup-')).length, 1, 'each tag warns once');
  } finally {
    console.warn = previousWarn;
  }
});

test('development reports a lazy-only component whose static import still waits for its template', () => {
  const warnings: string[] = [];
  const previousWarn = console.warn;
  console.warn = (...args: unknown[]) => { warnings.push(String(args[0])); };
  try {
    // Statically imported: the class is declared, but WebUI defines the custom
    // element only once its template arrives with the region's pack.
    class PendingPanel extends TemplateElement {}
    PendingPanel.define('pending-panel');
    assert.equal(customElements.get('pending-panel'), undefined);
    registerGeneratedLazyScripts({ [region(23)]: { 'pending-panel': () => Promise.resolve() } });
    for (const callback of idleCallbacks.splice(0)) callback();
    assert.deepEqual(warnings.filter(message => message.includes('pending-panel')), [
      '[WebUI] <pending-panel> is only used inside lazy regions but was defined at startup; remove its static import so it loads with its region.',
    ]);
  } finally {
    console.warn = previousWarn;
  }
});

test('a speculative load before the window loads defers scripts that an activation imports at once', async () => {
  const id = region(30);
  const url = '_webui/packs/test-shell.0030.json';
  const panel = deferredLoader('deferred-panel');
  registerGeneratedLazyScripts({ [id]: { 'deferred-panel': panel.load } });
  const host = shell({ [id]: url });
  host.$meta!.c = [[[[0], [0]], id, [0, 0], 4]];
  host.$meta!.p = ['open'];
  page.readyState = 'interactive';
  try {
    requests.length = 0;
    mounts.length = 0;
    host.$prefetch();
    assert.deepEqual(requests, [{ url, priority: 'low' }]);
    assert.equal(panel.calls, 0, 'the scripts wait for the window load event');
    serve(id, url);
    await tick();
    assert.ok(browser.__webui.templates?.[id], 'the pack installed');

    host.$toggleCond(binding(id), 0);
    assert.equal(panel.calls, 1, 'activation imports the scripts at once');
    let settled = false;
    const done = host.$whenRendered().then(() => { settled = true; });
    await tick();
    assert.equal(settled, false, '$whenRendered() waits for the scripts');
    panel.release();
    await done;
    assert.equal(mounts.length, 1);
    page.readyState = 'complete';
    browser.dispatchEvent(new Event('load'));
    assert.equal(panel.calls, 1, 'the deferred import finds the loaded element');
  } finally {
    page.readyState = 'complete';
  }
});

/**
 * Record calls to the stylesheet hooks that `styles.js` installs. Before the
 * window loads they hold low-priority work and return nothing to wait for.
 */
function captureStyles(prepared: () => Promise<void> | undefined = () => undefined): {
  calls: [hook: string, list: readonly string[], priority: RequestPriority | undefined][];
  restore(): void;
} {
  const calls: [string, readonly string[], RequestPriority | undefined][] = [];
  const target = browser as unknown as Window;
  target.__webuiPreloadStyles = (hrefs, priority) => { calls.push(['preload', hrefs, priority]); return undefined; };
  target.__webuiPrepareResources = (ids, priority) => { calls.push(['prepare', ids, priority]); return prepared(); };
  return {
    calls,
    restore(): void {
      delete target.__webuiPreloadStyles;
      delete target.__webuiPrepareResources;
    },
  };
}

/** A shell whose template holds one demand region with link stylesheets. */
function styledShell(id: string, url: string): Shell {
  const host = shell({ [id]: url });
  host.$meta!.c = [[[[0], [0]], id, [0, 0], 4]];
  host.$meta!.p = ['open'];
  host.$meta!.lc = { [id]: ['region.css'] };
  return host;
}

test('a speculative load hands its stylesheets to styles.js at low priority and waits for nothing it holds', async () => {
  const id = region(50);
  const url = '_webui/packs/test-shell.0050.json';
  const styles = captureStyles();
  const host = styledShell(id, url);
  page.readyState = 'interactive';
  try {
    requests.length = 0;
    mounts.length = 0;
    host.$prefetch();
    assert.deepEqual(requests, [{ url, priority: 'low' }]);
    assert.deepEqual(styles.calls, [['preload', ['region.css'], 'low']], 'the stylesheets go beside the pack');
    serve(id, url);
    await tick();
    assert.deepEqual(styles.calls.at(-1), ['prepare', [id], 'low']);
    host.$toggleCond(binding(id), 0);
    assert.equal(mounts.length, 1, 'the region mounts without waiting for its stylesheets');
  } finally {
    page.readyState = 'complete';
    styles.restore();
  }
});

test('an activation starts its stylesheets at once, also when it joins a speculative pack', async () => {
  const id = region(51);
  const url = '_webui/packs/test-shell.0051.json';
  const styles = captureStyles();
  const host = styledShell(id, url);
  page.readyState = 'interactive';
  try {
    mounts.length = 0;
    host.$prefetch();
    host.$toggleCond(binding(id), 0);
    assert.deepEqual(styles.calls, [
      ['preload', ['region.css'], 'low'],
      ['preload', ['region.css'], 'high'],
    ], 'they start at activation priority while the pack loads');
    serve(id, url);
    await host.$whenRendered();
    assert.equal(mounts.length, 1);
  } finally {
    page.readyState = 'complete';
    styles.restore();
  }
});

test('an install waits for the stylesheets that styles.js prepares', async () => {
  const id = region(52);
  const url = '_webui/packs/test-shell.0052.json';
  const prepared = Promise.withResolvers<void>();
  const styles = captureStyles(() => prepared.promise);
  const host = styledShell(id, url);
  try {
    mounts.length = 0;
    host.$toggleCond(binding(id), 0);
    serve(id, url);
    await tick();
    assert.deepEqual(styles.calls.at(-1), ['prepare', [id], 'high']);
    assert.equal(mounts.length, 0, 'the region waits for its stylesheets');
    prepared.resolve();
    await host.$whenRendered();
    assert.equal(mounts.length, 1);
  } finally {
    styles.restore();
  }
});

test('an activation after a speculative install starts its stylesheets with its scripts', async () => {
  const id = region(53);
  const url = '_webui/packs/test-shell.0053.json';
  const card = deferredLoader('styled-card');
  registerGeneratedLazyScripts({ [id]: { 'styled-card': card.load } });
  const styles = captureStyles();
  const host = styledShell(id, url);
  page.readyState = 'interactive';
  try {
    mounts.length = 0;
    host.$prefetch();
    serve(id, url);
    await tick();
    assert.ok(browser.__webui.templates?.[id], 'the speculative load installed the pack');
    assert.equal(card.calls, 0, 'its scripts wait for the window load event');
    host.$prefetch();
    const preloads = (): number => styles.calls.filter(([hook]) => hook === 'preload').length;
    assert.equal(preloads(), 1, 'another speculative load starts nothing for an installed pack');

    host.$toggleCond(binding(id), 0);
    assert.equal(card.calls, 1);
    assert.deepEqual(styles.calls.at(-1), ['preload', ['region.css'], 'high'], 'the stylesheets start with the scripts');
    assert.equal(mounts.length, 0, 'the body waits for its scripts');
    card.release();
    await host.$whenRendered();
    assert.equal(mounts.length, 1);
    assert.equal(preloads(), 2);
  } finally {
    page.readyState = 'complete';
    styles.restore();
  }
});

test('development warns once when a pack registers scripted components nothing loads or declares', async () => {
  const warnings: string[] = [];
  const previousWarn = console.warn;
  console.warn = (...args: unknown[]) => { warnings.push(String(args[0])); };
  try {
    class PackDeclared extends TemplateElement {}
    PackDeclared.define('pack-declared');
    defined.set('pack-defined', class {});
    const component = (extra: Partial<TemplateMeta> = {}): TemplateMeta => ({ v: 8, h: '<p></p>', ...extra });
    const install = async (id: string, url: string, templates: Record<string, TemplateMeta>): Promise<void> => {
      const host = shell({ [id]: url });
      host.$toggleCond(binding(id), 0);
      response(url).resolve(new Response(JSON.stringify({
        type: 'webui-pack',
        version: 1,
        fragment: id,
        inventory: '',
        styleInventory: '',
        required: [id],
        bits: {},
        templates: { [id]: template(id), ...templates },
      })));
      await host.$whenRendered();
    };
    registerGeneratedLazyScripts({ [region(40)]: { 'pack-loaded': () => {
      defined.set('pack-loaded', class {});
      return Promise.resolve();
    } } });
    await install(region(40), '_webui/packs/test-shell.0040.json', {
      'pack-loaded': component(),
      'pack-declared': component(),
      'pack-defined': component(),
      'pack-scriptless': component({ th: 1 }),
      'pack-missing': component(),
      'pack-forgotten': component(),
    });
    const expected = '[WebUI] Lazy region "test-shell::lazy:@40" registered <pack-missing>, <pack-forgotten>, '
      + 'but no script defines them, so they render empty. '
      + 'Import lazy.webui.js before starting the runtime.';
    assert.deepEqual(warnings, [expected]);
    await install(region(41), '_webui/packs/test-shell.0041.json', { 'pack-unloaded': component() });
    assert.deepEqual(warnings, [expected], 'it warns once');
  } finally {
    console.warn = previousWarn;
  }
});

test('generated region mappings share tag imports without starting them at registration', async () => {
  const first = region(100);
  const second = region(101);
  const shared = deferredLoader('custom-shared');
  const table = { 'custom-shared': shared.load };
  registerLazyScripts({ [first]: ['custom-shared'], [second]: ['custom-shared'] }, table);
  assert.equal(shared.calls, 0);
  const a = scripts.loadScripts(first);
  const b = scripts.loadScripts(second);
  assert.equal(shared.calls, 1, 'overlapping regions share the generated loader');
  shared.release();
  await Promise.all([a, b]);
  assert.equal(scripts.loadScripts(first), undefined);
});

test('incomplete generated mappings reject explicitly when their region is needed', async () => {
  const id = region(102);
  let calls = 0;
  registerLazyScripts({
    [id]: ['mapped-card'],
    [region(103)]: ['missing-card'],
  }, {
    'mapped-card': () => { calls++; return Promise.resolve(); },
  });
  assert.equal(calls, 0);
  const missing = scripts.loadScripts(region(103));
  assert.ok(missing);
  await assert.rejects(missing, /Lazy module did not declare <missing-card>/);
  assert.equal(calls, 0, 'unrelated loaders stay cold');
});

test('synchronous generated import errors reject $whenRendered and recover on explicit reactivation', async () => {
  const id = region(104);
  const url = '_webui/packs/test-shell.0104.json';
  const failure = new Error('application loader failed synchronously');
  let fail = true;
  registerLazyScripts({ [id]: ['sync-card'] }, {
    'sync-card': () => {
      if (fail) throw failure;
      defined.set('sync-card', class {});
      return Promise.resolve();
    },
  });
  const host = shell({ [id]: url });
  const errors: unknown[] = [];
  host.addEventListener('lazyerror', event => {
    event.preventDefault();
    errors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  const c = binding(id);
  assert.doesNotThrow(() => host.$toggleCond(c, 0));
  serve(id, url);
  await assert.rejects(host.$whenRendered(), error => error === failure);
  assert.deepEqual(errors, [failure]);
  fail = false;
  await host.$whenRendered();
  assert.equal(defined.has('sync-card'), false, '$whenRendered() must not implicitly retry');
  host.$toggleCond(c, 0);
  await host.$whenRendered();
  assert.ok(defined.has('sync-card'));
});

test('a fulfilled loader without a declaration is cached as a terminal failure, never as ready', async () => {
  const id = region(105);
  let calls = 0;
  registerLazyScripts({ [id]: ['unfulfilled-card'] }, {
    'unfulfilled-card': () => { calls++; return Promise.resolve(); },
  });
  const first = scripts.loadScripts(id);
  assert.ok(first);
  await assert.rejects(first, /Lazy module did not declare <unfulfilled-card>/);
  const retry = scripts.loadScripts(id);
  assert.ok(retry);
  await assert.rejects(retry, /Lazy module did not declare <unfulfilled-card>/);
  assert.equal(calls, 1, 'terminal missing declaration does not re-invoke the loader');
});

test('rejected native ES module imports are terminal and reported at most once', async () => {
  const cases: [ordinal: number, tag: string, error: Error][] = [
    [107, 'native-chrome-card', new TypeError('Failed to fetch dynamically imported module: https://example.test/chunk.js')],
    [108, 'native-firefox-card', new TypeError('error loading dynamically imported module: https://example.test/chunk.js')],
    [109, 'native-safari-card', new TypeError('Importing a module script failed.')],
    [110, 'native-syntax-card', new SyntaxError('Unexpected token <')],
  ];
  for (const [ordinal, tag, failure] of cases) {
    const id = region(ordinal);
    const url = `_webui/packs/test-shell.0${ordinal}.json`;
    let calls = 0;
    registerLazyScripts({ [id]: [tag] }, {
      [tag]: () => {
        calls++;
        return Promise.reject(failure);
      },
    });
    const host = shell({ [id]: url });
    let lazyErrors = 0;
    host.addEventListener('lazyerror', () => { lazyErrors++; });
    reported.length = 0;
    const c = binding(id);
    host.$toggleCond(c, 0);
    serve(id, url);
    await assert.rejects(host.$whenRendered(), error => error === failure);
    assert.equal(calls, 1);
    assert.equal(lazyErrors, 1);
    assert.equal(reported.length, 1);

    // Subsequent $whenRendered() and explicit reopen must not re-invoke import() or re-report.
    await host.$whenRendered();
    const closed = binding(id, false);
    c.meta = closed.meta;
    host.$toggleCond(c, 0);
    c.meta = binding(id, true).meta;
    host.$toggleCond(c, 0);
    await assert.rejects(host.$whenRendered(), error => error === failure);
    assert.equal(calls, 1, `${tag} must not re-invoke rejected native import()`);
    assert.equal(lazyErrors, 1, `${tag} must report lazyerror at most once`);
    assert.equal(reported.length, 1, `${tag} must call reportError at most once`);
  }
});

test('a module evaluation error rejecting with the same cached exception becomes terminal without re-reporting', async () => {
  const id = region(111);
  const url = '_webui/packs/test-shell.0111.json';
  const cachedEvalError = new Error('top-level module evaluation failed');
  let calls = 0;
  registerLazyScripts({ [id]: ['eval-error-card'] }, {
    'eval-error-card': () => {
      calls++;
      return Promise.reject(cachedEvalError);
    },
  });
  const host = shell({ [id]: url });
  let lazyErrors = 0;
  host.addEventListener('lazyerror', () => { lazyErrors++; });
  reported.length = 0;
  const c = binding(id);
  host.$toggleCond(c, 0);
  serve(id, url);
  await assert.rejects(host.$whenRendered(), error => error === cachedEvalError);
  assert.equal(calls, 1);
  assert.equal(lazyErrors, 1);
  assert.equal(reported.length, 1);

  // Explicit retry sees the identical cached rejection and promotes it to terminal without re-reporting.
  host.$toggleCond(c, 0);
  await assert.rejects(host.$whenRendered(), error => error === cachedEvalError);
  assert.equal(calls, 2);
  assert.equal(lazyErrors, 1, 'identical cached rejection must not re-dispatch lazyerror');
  assert.equal(reported.length, 1, 'identical cached rejection must not re-invoke reportError');

  // Further retries never call the loader again.
  c.meta = binding(id, false).meta;
  host.$toggleCond(c, 0);
  c.meta = binding(id, true).meta;
  host.$toggleCond(c, 0);
  await assert.rejects(host.$whenRendered(), error => error === cachedEvalError);
  assert.equal(calls, 2, 'promoted terminal error must not invoke loader again');
  assert.equal(lazyErrors, 1);
  assert.equal(reported.length, 1);
});

test('a terminal undefined script rejection deduplicates per owner and globally without affecting unrelated loads', async () => {
  const brokenId = region(112);
  const brokenUrl = '_webui/packs/test-shell.0112.json';
  const healthyId = region(113);
  const healthyUrl = '_webui/packs/test-shell.0113.json';
  const transientId = region(114);
  const transientUrl = '_webui/packs/test-shell.0114.json';
  let calls = 0;
  let transientCalls = 0;
  registerLazyScripts({
    [brokenId]: ['undef-error-card'],
    [transientId]: ['transient-undef-card'],
  }, {
    'undef-error-card': () => {
      calls++;
      return Promise.reject(undefined);
    },
    'transient-undef-card': () => {
      transientCalls++;
      if (transientCalls === 1) return Promise.reject(undefined);
      defined.set('transient-undef-card', class {});
      return Promise.resolve();
    },
  });
  const host = shell({
    [brokenId]: brokenUrl,
    [healthyId]: healthyUrl,
    [transientId]: transientUrl,
  });
  host.$meta!.c = [[[[0], [0]], healthyId, [0, 0], 4]];
  host.$meta!.p = ['open'];
  const hostErrors: unknown[] = [];
  host.addEventListener('lazyerror', event => {
    hostErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  reported.length = 0;

  const c = binding(brokenId);
  host.$toggleCond(c, 0);
  serve(brokenId, brokenUrl);
  await assert.rejects(host.$whenRendered(), error => error === undefined);
  assert.equal(calls, 1);
  assert.deepEqual(hostErrors, [undefined]);
  assert.deepEqual(reported, [undefined]);

  // Close and reopen so the second identical `undefined` rejection promotes to terminal.
  c.meta = binding(brokenId, false).meta;
  host.$toggleCond(c, 0);
  c.meta = binding(brokenId, true).meta;
  host.$toggleCond(c, 0);
  await assert.rejects(host.$whenRendered(), error => error === undefined);
  assert.equal(calls, 2);
  assert.deepEqual(hostErrors, [undefined], 'promoting identical primitive rejection does not re-dispatch lazyerror');
  assert.deepEqual(reported, [undefined], 'promoting identical primitive rejection does not re-invoke reportError');

  // Reopening a third and fourth time must not invoke the loader or re-report.
  for (let i = 0; i < 2; i++) {
    c.meta = binding(brokenId, false).meta;
    host.$toggleCond(c, 0);
    c.meta = binding(brokenId, true).meta;
    host.$toggleCond(c, 0);
    await assert.rejects(host.$whenRendered(), error => error === undefined);
  }
  assert.equal(calls, 2, 'cached primitive failure does not re-invoke loader');
  assert.deepEqual(hostErrors, [undefined], 'cached primitive failure does not re-dispatch lazyerror on reopen');
  assert.deepEqual(reported, [undefined], 'cached primitive failure does not re-invoke reportError on reopen');

  // A second mounted owner still receives lazyerror once with the original `undefined` reason,
  // while global uncanceled reportError remains deduplicated.
  const secondHost = shell({ [brokenId]: brokenUrl });
  const secondErrors: unknown[] = [];
  secondHost.addEventListener('lazyerror', event => {
    secondErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  const secondBinding = binding(brokenId);
  secondHost.$toggleCond(secondBinding, 0);
  await assert.rejects(secondHost.$whenRendered(), error => error === undefined);
  assert.equal(calls, 2);
  assert.deepEqual(secondErrors, [undefined], 'second owner receives lazyerror once with raw primitive reason');
  assert.deepEqual(reported, [undefined], 'global reportError does not repeat for second owner');

  secondBinding.meta = binding(brokenId, false).meta;
  secondHost.$toggleCond(secondBinding, 0);
  secondBinding.meta = binding(brokenId, true).meta;
  secondHost.$toggleCond(secondBinding, 0);
  await assert.rejects(secondHost.$whenRendered(), error => error === undefined);
  assert.deepEqual(secondErrors, [undefined], 'second owner does not receive duplicate lazyerror on reopen');
  assert.deepEqual(reported, [undefined]);

  // Another script rejecting with `undefined` once remains transient and recovers on reopen.
  const transientBinding = binding(transientId);
  host.$toggleCond(transientBinding, 0);
  serve(transientId, transientUrl);
  await assert.rejects(host.$whenRendered(), error => error === undefined);
  assert.equal(transientCalls, 1);
  transientBinding.meta = binding(transientId, false).meta;
  host.$toggleCond(transientBinding, 0);
  transientBinding.meta = binding(transientId, true).meta;
  host.$toggleCond(transientBinding, 0);
  await host.$whenRendered();
  assert.equal(transientCalls, 2);
  assert.ok(defined.has('transient-undef-card'), 'unrelated tag rejecting once with undefined stays transient');

  // Speculative prefetch and activation for an unrelated pack must still fetch and install normally.
  requests.length = 0;
  assert.doesNotThrow(() => host.$prefetch('open'));
  assert.deepEqual(requests, [{ url: healthyUrl, priority: 'high' }]);
  serve(healthyId, healthyUrl);
  await tick();
  assert.ok(browser.__webui.templates?.[healthyId], 'unrelated pack still loads and installs');
});

test('two tags sharing one cached module SyntaxError deduplicate notifications per owner and globally', async () => {
  const firstId = region(115);
  const firstUrl = '_webui/packs/test-shell.0115.json';
  const secondId = region(116);
  const secondUrl = '_webui/packs/test-shell.0116.json';
  const sharedSyntaxError = new SyntaxError('Unexpected token in shared module facade');
  let alphaCalls = 0;
  let betaCalls = 0;
  registerLazyScripts({
    [firstId]: ['facade-alpha-card'],
    [secondId]: ['facade-beta-card'],
  }, {
    'facade-alpha-card': () => { alphaCalls++; return Promise.reject(sharedSyntaxError); },
    'facade-beta-card': () => { betaCalls++; return Promise.reject(sharedSyntaxError); },
  });

  const host = shell({ [firstId]: firstUrl, [secondId]: secondUrl });
  const hostErrors: unknown[] = [];
  host.addEventListener('lazyerror', event => {
    hostErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  reported.length = 0;

  const firstBinding = binding(firstId);
  host.$toggleCond(firstBinding, 0);
  serve(firstId, firstUrl);
  await assert.rejects(host.$whenRendered(), error => error === sharedSyntaxError);
  assert.equal(alphaCalls, 1);
  assert.deepEqual(hostErrors, [sharedSyntaxError]);
  assert.deepEqual(reported, [sharedSyntaxError]);

  // Opening a second region on the same owner whose tag hits the same cached SyntaxError
  // must not re-dispatch lazyerror or re-call reportError().
  const secondBinding = binding(secondId);
  host.$toggleCond(secondBinding, 0);
  serve(secondId, secondUrl);
  await assert.rejects(host.$whenRendered(), error => error === sharedSyntaxError);
  assert.equal(betaCalls, 1);
  assert.deepEqual(hostErrors, [sharedSyntaxError], 'same owner receives at most one lazyerror for shared module error');
  assert.deepEqual(reported, [sharedSyntaxError], 'global reportError fires at most once for shared module error');

  // Reopening either region on the same owner does not re-invoke loaders or re-report.
  secondBinding.meta = binding(secondId, false).meta;
  host.$toggleCond(secondBinding, 0);
  secondBinding.meta = binding(secondId, true).meta;
  host.$toggleCond(secondBinding, 0);
  await assert.rejects(host.$whenRendered(), error => error === sharedSyntaxError);
  assert.equal(betaCalls, 1, 'terminal per-tag failure stays cached');
  assert.deepEqual(hostErrors, [sharedSyntaxError]);
  assert.deepEqual(reported, [sharedSyntaxError]);

  // A different mounted owner still receives its first lazyerror without repeating global reportError().
  const otherHost = shell({ [secondId]: secondUrl });
  const otherErrors: unknown[] = [];
  otherHost.addEventListener('lazyerror', event => {
    otherErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  const otherBinding = binding(secondId);
  otherHost.$toggleCond(otherBinding, 0);
  await assert.rejects(otherHost.$whenRendered(), error => error === sharedSyntaxError);
  assert.equal(betaCalls, 1);
  assert.deepEqual(otherErrors, [sharedSyntaxError], 'different owner still receives its first lazyerror');
  assert.deepEqual(reported, [sharedSyntaxError], 'global reportError remains deduplicated across owners');

  otherBinding.meta = binding(secondId, false).meta;
  otherHost.$toggleCond(otherBinding, 0);
  otherBinding.meta = binding(secondId, true).meta;
  otherHost.$toggleCond(otherBinding, 0);
  await assert.rejects(otherHost.$whenRendered(), error => error === sharedSyntaxError);
  assert.deepEqual(otherErrors, [sharedSyntaxError], 'different owner does not receive duplicate lazyerror on reopen');
  assert.deepEqual(reported, [sharedSyntaxError]);
});

test('a repeated NaN script rejection becomes terminal while differing rejection reasons stay retryable', async () => {
  const nanId = region(117);
  const nanUrl = '_webui/packs/test-shell.0117.json';
  const controlId = region(118);
  const controlUrl = '_webui/packs/test-shell.0118.json';
  let nanCalls = 0;
  const controlReasons: unknown[] = [Number.NaN, 'transient-string', 0, -0];
  let controlCalls = 0;
  registerLazyScripts({
    [nanId]: ['nan-error-card'],
    [controlId]: ['varying-reason-card'],
  }, {
    'nan-error-card': () => {
      nanCalls++;
      return Promise.reject(Number.NaN);
    },
    'varying-reason-card': () => {
      const idx = controlCalls++;
      if (idx < controlReasons.length) return Promise.reject(controlReasons[idx]);
      defined.set('varying-reason-card', class {});
      return Promise.resolve();
    },
  });

  const host = shell({ [nanId]: nanUrl, [controlId]: controlUrl });
  const hostErrors: unknown[] = [];
  host.addEventListener('lazyerror', event => {
    hostErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  reported.length = 0;

  // Attempt 1: transient NaN rejection reports once.
  const nanBinding = binding(nanId);
  host.$toggleCond(nanBinding, 0);
  serve(nanId, nanUrl);
  await assert.rejects(host.$whenRendered(), error => Object.is(error, Number.NaN));
  assert.equal(nanCalls, 1);
  assert.equal(hostErrors.length, 1);
  assert.ok(Object.is(hostErrors[0], Number.NaN));
  assert.equal(reported.length, 1);
  assert.ok(Object.is(reported[0], Number.NaN));

  // Attempt 2: identical NaN rejection promotes to terminal via Object.is without re-reporting.
  nanBinding.meta = binding(nanId, false).meta;
  host.$toggleCond(nanBinding, 0);
  nanBinding.meta = binding(nanId, true).meta;
  host.$toggleCond(nanBinding, 0);
  await assert.rejects(host.$whenRendered(), error => Object.is(error, Number.NaN));
  assert.equal(nanCalls, 2);
  assert.equal(hostErrors.length, 1, 'promoting repeated NaN rejection does not re-dispatch lazyerror');
  assert.equal(reported.length, 1, 'promoting repeated NaN rejection does not re-invoke reportError');

  // Attempts 3 and 4: cached terminal NaN failure never re-invokes loader or re-reports.
  for (let i = 0; i < 2; i++) {
    nanBinding.meta = binding(nanId, false).meta;
    host.$toggleCond(nanBinding, 0);
    nanBinding.meta = binding(nanId, true).meta;
    host.$toggleCond(nanBinding, 0);
    await assert.rejects(host.$whenRendered(), error => Object.is(error, Number.NaN));
  }
  assert.equal(nanCalls, 2, 'terminal NaN failure does not re-invoke loader');
  assert.equal(hostErrors.length, 1, 'terminal NaN failure does not re-dispatch lazyerror on reopen');
  assert.equal(reported.length, 1, 'terminal NaN failure does not re-invoke reportError on reopen');

  // A second owner still receives lazyerror once with raw NaN while global reportError stays at 1.
  const secondHost = shell({ [nanId]: nanUrl });
  const secondErrors: unknown[] = [];
  secondHost.addEventListener('lazyerror', event => {
    secondErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  const secondBinding = binding(nanId);
  secondHost.$toggleCond(secondBinding, 0);
  await assert.rejects(secondHost.$whenRendered(), error => Object.is(error, Number.NaN));
  assert.equal(nanCalls, 2);
  assert.equal(secondErrors.length, 1);
  assert.ok(Object.is(secondErrors[0], Number.NaN));
  assert.equal(reported.length, 1);

  // Control: differing rejection reasons (including NaN -> string -> +0 -> -0) stay transient and recover.
  const controlHost = shell({ [controlId]: controlUrl });
  const controlErrors: unknown[] = [];
  controlHost.addEventListener('lazyerror', event => {
    event.preventDefault();
    controlErrors.push((event as CustomEvent<{ error: unknown }>).detail.error);
  });
  const controlBinding = binding(controlId);
  controlHost.$toggleCond(controlBinding, 0);
  serve(controlId, controlUrl);
  for (let i = 0; i < controlReasons.length; i++) {
    if (i > 0) {
      controlBinding.meta = binding(controlId, false).meta;
      controlHost.$toggleCond(controlBinding, 0);
      controlBinding.meta = binding(controlId, true).meta;
      controlHost.$toggleCond(controlBinding, 0);
    }
    await assert.rejects(controlHost.$whenRendered(), error => Object.is(error, controlReasons[i]));
  }
  assert.equal(controlCalls, controlReasons.length);
  assert.equal(controlErrors.length, controlReasons.length, 'each distinct transient rejection dispatches lazyerror');
  for (let i = 0; i < controlReasons.length; i++) {
    assert.ok(Object.is(controlErrors[i], controlReasons[i]));
  }
  controlBinding.meta = binding(controlId, false).meta;
  controlHost.$toggleCond(controlBinding, 0);
  controlBinding.meta = binding(controlId, true).meta;
  controlHost.$toggleCond(controlBinding, 0);
  await controlHost.$whenRendered();
  assert.equal(controlCalls, controlReasons.length + 1);
  assert.ok(defined.has('varying-reason-card'), 'differing rejection reasons remain retryable until recovery');
});

test('sidecar hooks register nested region loaders when the owner is pre-declared or hydrates SSR-open', async () => {
  const nestedRegion = 'sidecar-owner::lazy:@0';
  // Pre-declare the owner before any region load runs!
  defined.set('sidecar-owner', class {});
  let sidecarLoads = 0;
  let leafLoads = 0;

  registerLazyScripts({
    'test-shell::lazy:@900': ['sidecar-owner'],
    'lazy:sidecar-owner': [],
  }, {
    'lazy:sidecar-owner': async () => {
      sidecarLoads++;
      registerLazyScripts({
        [nestedRegion]: ['sidecar-leaf'],
      }, {
        'sidecar-leaf': async () => {
          leafLoads++;
          defined.set('sidecar-leaf', class {});
        },
      });
    },
    'sidecar-owner': async () => {
      throw new Error('pre-declared owner loader should be skipped');
    },
  });

  // Case 1: SSR-open nested region hydration resolves sidecar and loads nested leaf script.
  const ssrHost = shell({});
  ssrHost.$mount({ v: 8, f: nestedRegion, o: 'sidecar-owner', h: '<p></p>' });
  await ssrHost.$whenRendered();
  assert.equal(sidecarLoads, 1, 'sidecar hook loaded despite pre-declared owner');
  assert.equal(leafLoads, 1, 'nested leaf script loaded during SSR hydration');
  assert.ok(defined.has('sidecar-leaf'));

  // Case 2: Client activation of a second nested region on another pre-declared owner.
  const nestedRegion2 = 'sidecar-owner-b::lazy:@0';
  defined.set('sidecar-owner-b', class {});
  let leafBLoads = 0;
  registerLazyScripts({ 'lazy:sidecar-owner-b': [] }, {
    'lazy:sidecar-owner-b': async () => {
      registerLazyScripts({
        [nestedRegion2]: ['sidecar-leaf-b'],
      }, {
        'sidecar-leaf-b': async () => {
          leafBLoads++;
          defined.set('sidecar-leaf-b', class {});
        },
      });
    },
  });
  await scripts.loadScripts(nestedRegion2);
  assert.equal(leafBLoads, 1);
  assert.ok(defined.has('sidecar-leaf-b'));

  // Case 3: Scriptless sibling region on a split owner returns synchronously after sidecar consumption
  // instead of recursively re-importing the sidecar!
  const scriptlessSibling = 'sidecar-owner-b::lazy:@1';
  assert.equal(scripts.loadScripts(scriptlessSibling), undefined);

  // Case 4: Terminal module SyntaxError on a sidecar import caches a terminal ScriptFailure box.
  const brokenOwnerRegion = 'broken-sidecar-owner::lazy:@0';
  defined.set('broken-sidecar-owner', class {});
  let brokenCalls = 0;
  const syntaxErr = new SyntaxError('Unexpected token in sidecar');
  registerLazyScripts({ 'lazy:broken-sidecar-owner': [] }, {
    'lazy:broken-sidecar-owner': async () => {
      brokenCalls++;
      throw syntaxErr;
    },
  });
  await assert.rejects(scripts.loadScripts(brokenOwnerRegion)!, /Unexpected token in sidecar/);
  const failureBox = scripts.loadScripts(brokenOwnerRegion, { value: syntaxErr }) as unknown as [unknown, Promise<void>?];
  assert.ok(Array.isArray(failureBox) && failureBox[1] !== undefined, 'sidecar SyntaxError must be classified terminal');
  await assert.rejects(scripts.loadScripts(brokenOwnerRegion)!, /Unexpected token in sidecar/);
  assert.equal(brokenCalls, 1, 'terminal sidecar failure must not re-invoke loader');
});

test('a failed application resource preparation retries even after declaring its tag', async () => {
  const id = region(106);
  const failure = new Error('stylesheet failed');
  let calls = 0;
  registerLazyScripts({ [id]: ['resource-card'] }, {
    'resource-card': async () => {
      defined.set('resource-card', class {});
      if (++calls === 1) throw failure;
    },
  });
  const first = scripts.loadScripts(id);
  assert.ok(first);
  await assert.rejects(first, error => error === failure);
  const retry = scripts.loadScripts(id);
  assert.ok(retry, 'the declaration must not mask failed resource preparation');
  await retry;
  assert.equal(calls, 2);
  assert.equal(scripts.loadScripts(id), undefined);
});

test('synchronous mount of already-warmed and background-recovered regions dispatches lazyload once', async () => {
  // Case 1: Already-warmed region via $prefetch() mounts synchronously and dispatches lazyload once.
  const warmedId = region(120);
  const warmedUrl = '_webui/packs/test-shell.0120.json';
  const warmedHost = shell({ [warmedId]: warmedUrl });
  warmedHost.$meta!.c = [[[[0], [0]], warmedId, [0, 0], 4]];
  warmedHost.$meta!.p = ['open'];
  const warmedLoads: { region: string; url: string | undefined; recovered: boolean }[] = [];
  warmedHost.addEventListener('lazyload', event => {
    warmedLoads.push((event as CustomEvent<{ region: string; url: string | undefined; recovered: boolean }>).detail);
  });
  warmedHost.$prefetch('open');
  serve(warmedId, warmedUrl);
  await tick();
  assert.ok(browser.__webui.templates?.[warmedId], 'pack warmed before activation');
  assert.equal(warmedLoads.length, 0, 'prefetch alone never dispatches lazyload');

  const warmedSlot = binding(warmedId);
  warmedHost.$toggleCond(warmedSlot, 0);
  assert.deepEqual<unknown>(warmedLoads, [{ region: warmedId, url: warmedUrl, recovered: false }]);
  // Subsequent $toggleCond while already mounted must not re-dispatch lazyload.
  warmedHost.$toggleCond(warmedSlot, 0);
  assert.equal(warmedLoads.length, 1);

  // Case 2: Transient failure -> close -> retry starts -> close while retry in-flight ->
  // retry finishes in background -> synchronous reopen dispatches lazyload with recovered: true.
  const retryId = region(121);
  const retryUrl = '_webui/packs/test-shell.0121.json';
  const retryHost = shell({ [retryId]: retryUrl });
  const retryLoads: { region: string; url: string | undefined; recovered: boolean }[] = [];
  const retryErrors: { transient: boolean }[] = [];
  retryHost.addEventListener('lazyerror', event => {
    event.preventDefault();
    retryErrors.push((event as CustomEvent<{ transient: boolean }>).detail);
  });
  retryHost.addEventListener('lazyload', event => {
    retryLoads.push((event as CustomEvent<{ region: string; url: string | undefined; recovered: boolean }>).detail);
  });

  const retrySlot = binding(retryId);
  retryHost.$toggleCond(retrySlot, 0);
  response(retryUrl).resolve(new Response('unavailable', { status: 503 }));
  await assert.rejects(retryHost.$whenRendered(), /failed with HTTP 503/);
  assert.deepEqual<unknown>(retryErrors, [{ region: retryId, url: retryUrl, error: retryErrors[0] && (retryErrors[0] as { error?: unknown }).error, transient: true }]);
  assert.equal(retryLoads.length, 0);

  // Close, prepare a fresh pending fetch, reopen to start retry, then close BEFORE retry resolves!
  responses.delete(retryUrl);
  retrySlot.meta = binding(retryId, false).meta;
  retryHost.$toggleCond(retrySlot, 0);
  retrySlot.meta = binding(retryId, true).meta;
  retryHost.$toggleCond(retrySlot, 0);
  retrySlot.meta = binding(retryId, false).meta;
  retryHost.$toggleCond(retrySlot, 0);

  // Retry fetch finishes in the background while closed, warming the pack into the registry.
  serve(retryId, retryUrl);
  await tick();
  await tick();
  assert.ok(browser.__webui.templates?.[retryId], 'background retry installed the pack while closed');
  assert.equal(retryLoads.length, 0, 'closed slot must not dispatch lazyload in background');

  // Reopen synchronously from the warmed registry -> must dispatch lazyload with recovered: true!
  retrySlot.meta = binding(retryId, true).meta;
  retryHost.$toggleCond(retrySlot, 0);
  assert.deepEqual<unknown>(retryLoads, [{ region: retryId, url: retryUrl, recovered: true }]);

  // Closing and reopening again after clean recovery reports recovered: false.
  retrySlot.conds[0] = { parentNode: {}, getRootNode: () => undefined } as unknown as Comment;
  retryHost.$toggleCond(retrySlot, 0);
  assert.deepEqual<unknown>(retryLoads, [
    { region: retryId, url: retryUrl, recovered: true },
    { region: retryId, url: retryUrl, recovered: false },
  ]);
});

