// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Pack and script loading, prefetch triggers, activation, and release for lazy regions.
 *
 * `lazy-entry.ts` connects this module to the element. It has no element
 * dependency of its own, so it can be tested without a DOM.
 */

import {
  getTemplate,
  getTemplateRegistry,
  hasPendingTemplateDefinition,
  installTemplateRegistry,
  mergeInventoryBits,
} from './template-registry.js';
import { TEMPLATES_REGISTERED_EVENT } from './template-events.js';
import { fail } from './fail.js';
import { resolveAsset } from './asset-base.js';
import {
  loadScripts,
  warnUnscriptedComponents,
  type ScriptFailure,
} from './lazy-scripts.js';
import { afterLoad, idle, speculativeTemplates, waitForLoad } from './speculation.js';
import {
  associateRenderTask,
  cancelRenderTask,
  enterRenderTask,
  finishRenderTask,
  inScope,
  leaveRenderTask,
  observingRender,
  queueRenderTask,
  type RenderTask,
} from './render-completion.js';
import type { TemplateInstance } from './element/types.js';
import type { CompiledConditionalMeta, TemplateBlockMeta, TemplateMeta } from './template-types.js';

// A compile-time constant (see `lazy-entry.ts`): checks use the define
// expression itself so production builds drop development-only code.
declare const __WEBUI_DEV__: boolean;

/** Tiny activation handle allocated only for `<if lazy>` regions; ordinary `<if>` allocates none. */
export type LazyCondHandle = readonly [owner: TemplateInstance, index: number, r: string];

export interface LazyErrorDetail {
  readonly region: string;
  readonly url: string | undefined;
  readonly error: unknown;
  readonly transient: boolean;
}

export interface LazyLoadDetail {
  readonly region: string;
  readonly url: string | undefined;
  readonly recovered: boolean;
}

/** The element surface the runtime re-enters once a region's pack loads. */
export interface LazyHost extends Element {
  $toggleCond(owner: TemplateInstance, index: number): void;
  $destroy?(): void;
}

type Priority = 'high' | 'low' | 'auto';

interface TemplatePack {
  type?: unknown;
  version?: unknown;
  fragment?: unknown;
  shared?: readonly string[];
  required?: readonly string[];
  inventory?: string;
  styleInventory?: string;
  bits?: Readonly<Record<string, number>>;
  componentStyles?: unknown;
  templates?: Record<string, TemplateMeta>;
}

/** A region template this runtime registered and may release: `[bit, epoch]`. */
type Registration = readonly [bit: number | undefined, epoch: number | undefined];
/** A released region template held weakly for revival: `[bit, template]`. */
type Released = readonly [bit: number | undefined, template: WeakRef<TemplateMeta>];

/**
 * A region with a prefetch trigger: identity, pack URL, trigger code, and in
 * link builds the stylesheet paths its pack registers.
 */
type Armed = readonly [region: string, url: string, trigger: number, styles?: readonly string[]];

const LISTEN = { capture: true, passive: true };
const noop = (): void => {};
function mapEntry<K extends object, V>(map: WeakMap<K, V>, key: K, create: () => V): V;
function mapEntry<K, V>(map: Map<K, V>, key: K, create: () => V): V;
function mapEntry(map: Map<unknown, unknown> | WeakMap<object, unknown>, key: unknown, create: () => unknown): unknown {
  let value = map.get(key as never);
  if (!value) map.set(key as never, value = create());
  return value;
}
const owners = new WeakMap<TemplateBlockMeta, TemplateMeta>();
/** Regions with a prefetch trigger, by the block that contains their condition; `undefined` marks scanned roots. */
const armable = new WeakMap<TemplateBlockMeta, Armed[] | undefined>();
const loads = new Map<string, Promise<void>>();
/** IDs of the templates each pack published before its install last failed; absent once it succeeds. */
const unready = new Map<string, ReadonlySet<string>>();
const registered = new Map<string, Registration>();
const released = new Map<string, Released>();
/** Lazy-only activation handles cached per owner instance, indexed by conditional slot. */
const lazyHandles = new WeakMap<TemplateInstance, (LazyCondHandle | undefined)[]>();
/** Handles that mounted each region this runtime registered. */
const views = new Map<string, Set<WeakRef<LazyCondHandle>>>();
type ActivationKey = LazyCondHandle | string;

/** Return an existing lazy activation handle for `(owner, index)`, if one was allocated. */
export function findLazyHandle(owner: TemplateInstance, index: number): LazyCondHandle | undefined {
  return lazyHandles.get(owner)?.[index];
}

/** Return (or lazily allocate) the activation handle for one `<if lazy>` slot. */
export function getLazyHandle(owner: TemplateInstance, index: number, r: string): LazyCondHandle {
  return mapEntry(lazyHandles, owner, () => [])[index] ??= [owner, index, r];
}

interface Activation extends RenderTask {
  readonly element: LazyHost;
  i?: Set<TemplateInstance>;
  l?: ReturnType<typeof setTimeout>;
}

/** In-flight lazy activations, keyed by the particular active region. */
const pending = new WeakMap<Element, Map<ActivationKey, Activation>>();
/** SSR-open fragments whose scripts can upgrade existing descendants. */
const hydrating = new Set<Activation>();

function releaseLease(entry: Activation): void {
  const b = window.__webui as ({ _sl?: number; _rb?: () => void } | undefined);
  if (entry.l) {
    clearTimeout(entry.l);
    entry.l = undefined;
    if (b?._sl && !--b._sl) { delete b._sl; b._rb?.(); }
  }
}
/** Terminal pack promises, pack errors, and failed activation handles. */
const terminal = new WeakSet<object>();
/** Handles whose last activation suffered a transient failure, so recovery sets `recovered: true`. */
const failed = new WeakSet<LazyCondHandle>();
/** Owners already notified for a failure key (`host` for `lazyerror`, `notified` for global `reportError`). */
const notified = new WeakMap<object, WeakSet<object>>();
const lazyEvent = <T>(type: string, detail: T, cancelable?: boolean): CustomEvent<T> =>
  new CustomEvent(type, { bubbles: true, composed: true, cancelable, detail });
/** Intent, idle, and eager prefetch queues, keyed by owner tag (intent) or trigger code. */
const queues = new Map<string | number, Map<string, Armed>>();
let listening: boolean | undefined;
let releasing: boolean | undefined;

/** Ensure hosts with in-flight lazy activations settle at the microtask checkpoint on disconnect. */
export const disconnectPending = (host: LazyHost): void => {
  if (pending.has(host)) {
    queueMicrotask(() => !host.isConnected && pending.has(host) && host.$destroy?.());
  }
};

function forEachBlock(template: TemplateMeta, visit: (block: TemplateBlockMeta) => void): void {
  visit(template);
  if (template.b) for (const b of template.b) visit(b);
}

/** A loaded region or shared block, validated against its owner when given. */
export function resolve(id: string, owner?: string, mount?: boolean): TemplateMeta | undefined {
  const template = (mount ? revive(id) : undefined) ?? getTemplate(id);
  if (!template) return;
  if (owner !== undefined && (template.f !== id || template.o !== owner)) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `"${id}" does not belong to <${owner}>. Reload matching resources.`
        : 'Invalid.',
    );
  }
  if (!owners.has(template)) forEachBlock(template, block => owners.set(block, template));
  return template;
}

/** Reuse a released region template that is still alive instead of refetching it. */
function revive(id: string): TemplateMeta | undefined {
  const entry = released.get(id);
  const template = entry?.[1].deref();
  if (entry) released.delete(id);
  if (!template) return;
  const runtime = window.__webui ??= {};
  (runtime.templates ??= {})[id] = template;
  registered.set(id, [entry![0], runtime.inventoryEpoch]);
  writeBit(runtime, entry![0], true);
  return template;
}

export function load(
  region: string,
  url: string,
  priority: Priority = 'auto',
  styles?: readonly string[],
): Promise<unknown> {
  let pack = loads.get(url);
  if (terminal.has(pack as object)) return pack!;
  if (!pack && (unready.has(url) || !resolve(region, undefined, true))) {
    loads.set(url, pack = install(region, url, priority).catch((error: unknown) => {
      if (terminal.has(pack!)) terminal.add(error as object);
      else loads.delete(url);
      throw error;
    }));
  }
  const scripts = priority !== 'low' || !waitForLoad(() => { loadScripts(region)?.catch(noop); })
    ? loadScripts(region)
    : undefined;
  if (styles && (pack || priority !== 'low')) window.__webuiPreloadStyles?.(styles, priority);
  return Promise.all([pack, scripts]);
}

/** Whether a pack has not finished installing, so its region cannot mount yet. */
export const installing = (url: string): boolean => loads.has(url) || unready.has(url);

/** Fetch and register a pack's missing templates; resolves once they can mount. */
async function install(region: string, url: string, priority: Priority): Promise<void> {
  const response = await fetch(resolveAsset(url), {
    priority, signal: AbortSignal.timeout?.(10_000),
  } as RequestInit);
  if (!response.ok) {
    const s = response.status;
    if (s === 404 || s === 410) terminal.add(loads.get(url)!);
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `Lazy region pack ${url} failed with HTTP ${s}.`
      : `HTTP ${s}`);
  }
  const pack = await response.json() as TemplatePack;
  if (pack?.type !== 'webui-pack' || pack.version !== 1 || pack.fragment !== region) mismatch(url, region);
  const runtime = window.__webui ??= {};
  const epoch = runtime.inventoryEpoch;
  const registry = getTemplateRegistry();
  const templates = pack.templates;
  const stale = unready.get(url);
  let fresh: Record<string, TemplateMeta> | undefined;
  for (const id in templates) {
    if (!stale?.has(id) && (registry?.[id] || revive(id) || window.__webuiRetainTemplate?.(id))) continue;
    (fresh ??= {})[id] = templates[id];
    if (priority === 'low') speculativeTemplates.add(templates[id]);
  }
  const waits: unknown[] = pack.shared?.map(u => load(u, u, priority)) ?? [];
  if (fresh) {
    unready.set(url, new Set(Object.keys(fresh)));
    installTemplateRegistry();
    window.dispatchEvent(lazyEvent(TEMPLATES_REGISTERED_EVENT, {
      templates: fresh,
      componentStyles: pack.componentStyles,
      waitUntil: (ready: PromiseLike<unknown>) => waits.push(ready),
    }));
  }
  waits.push(window.__webuiPrepareResources?.(pack.required ?? [], priority));
  await Promise.all(waits);
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    if (fresh) warnUnscriptedComponents(region, fresh, hasPendingTemplateDefinition);
  }
  if (!resolve(region)) mismatch(url, region);
  if (fresh?.[region] && region.includes(':')) {
    registered.set(region, [pack.bits?.[region], epoch]);
  }
  if (epoch === runtime.inventoryEpoch) {
    runtime.inventory = mergeInventoryBits(runtime.inventory, pack.inventory);
    runtime.styleInventory = mergeInventoryBits(runtime.styleInventory, pack.styleInventory);
  }
  unready.delete(url);
  loads.delete(url);
}

/** Load an active region or wait for `prepare` once its template is ready; returns whether mounting waits. */
export function activate(
  host: LazyHost,
  handle: LazyCondHandle,
  url: string | undefined,
  styles?: readonly string[],
  prepare?: (meta: TemplateMeta) => Promise<unknown> | undefined,
): boolean {
  return terminal.has(handle) || !!track(host, handle, () => {
    const region = handle[2];
    const meta = prepare && !(url && installing(url)) ? resolve(region, host.localName, !!url) : undefined;
    return meta && (!url || !loadScripts(region)?.catch(noop))
      ? prepare!(meta)
      : url ? load(region, url, 'high', styles) : undefined;
  }, url);
}

/** Load the scripts of a region whose templates arrived with its open body. */
export function hydrated(host: LazyHost, region: string, instance?: TemplateInstance): void {
  const active = track(host, region, () => loadScripts(region));
  if (active) {
    if (instance) (active.i ??= new Set()).add(instance);
    const bag = window.__webui as ({ state?: unknown; _sl?: number } | undefined);
    if (!active.l && bag?.state) {
      bag._sl = (bag._sl ?? 0) + 1;
      (active.l = setTimeout(releaseLease, 15_000, active) as ReturnType<typeof setTimeout> & { unref?: () => void }).unref?.();
    }
    hydrating.add(active);
  }
}

function dropPending(host: LazyHost, entries: Map<ActivationKey, Activation>, key: ActivationKey): void {
  entries.delete(key);
  if (!entries.size) pending.delete(host);
}

function track(
  host: LazyHost,
  key: ActivationKey,
  start: () => Promise<unknown> | undefined,
  url?: string,
): Activation | undefined {
  const existing = pending.get(host)?.get(key);
  if (existing) {
    queueRenderTask(existing);
    return existing;
  }
  const work = start();
  if (!work) return;
  const entries = mapEntry(pending, host, () => new Map<ActivationKey, Activation>());
  const entry: Activation = { element: host };
  entries.set(key, entry);
  queueRenderTask(entry);
  const done = (error?: { readonly value: unknown }): void => {
    if (entries.get(key) !== entry) return;
    dropPending(host, entries, key);
    hydrating.delete(entry);
    releaseLease(entry);
    const before = enterRenderTask(entry);
    try {
      const handle = typeof key === 'string' ? undefined : key;
      const region = handle ? handle[2] : key as string;
      if (error) {
        const value = error.value;
        const box = loadScripts(region, error) as ScriptFailure | undefined;
        const permanent = box ? !!box[1] : terminal.has(value as object);
        if (handle) (permanent ? terminal : failed).add(handle);
        const seen = mapEntry(
          notified,
          (Object(value) === value ? value as object : box) ?? error,
          () => new WeakSet<object>(),
        );
        const once = (o: object): boolean => !(permanent && seen.has(o)) && !!seen.add(o);
        if (
          once(host)
          && host.dispatchEvent(lazyEvent<LazyErrorDetail>('lazyerror', { region, url, error: value, transient: !permanent }, true))
          && once(notified)
        ) {
          (globalThis.reportError ?? console.error)(value);
        }
      } else if (handle && handle[0].conds[handle[1]] !== undefined) {
        host.$toggleCond(handle[0], handle[1]);
      }
    } catch (thrown) {
      error ??= { value: thrown };
    } finally {
      leaveRenderTask(before);
      finishRenderTask(entry, error);
    }
  };
  work.then(() => done(), (value: unknown) => done({ value }));
  return entry;
}

/** A closed region no longer belongs to completions that captured its load. */
export function cancelActivation(host: LazyHost, handle: LazyCondHandle | undefined): void {
  if (!handle) return;
  terminal.delete(handle);
  const entries = pending.get(host);
  const entry = entries?.get(handle);
  if (!entry) return;
  dropPending(host, entries!, handle);
  cancelRenderTask(entry);
}

function within(inst: TemplateInstance | undefined, root: TemplateInstance): boolean {
  while (inst && inst !== root) inst = inst.parent;
  return !!inst;
}

/** Forget activations owned by an instance before its bindings are disposed. */
export function disposeActivations(host: LazyHost, root: TemplateInstance): void {
  const entries = pending.get(host);
  if (entries) for (const [key, entry] of entries) {
    if (typeof key === 'string') {
      if (!entry.i) continue;
      for (const instance of entry.i) if (within(instance, root)) entry.i.delete(instance);
      if (entry.i.size) continue;
      hydrating.delete(entry);
      releaseLease(entry);
    } else if (!within(key[0], root)) continue;
    dropPending(host, entries, key);
    cancelRenderTask(entry);
  }
}

/** Join upgrades inside an SSR-open fragment to its existing lazy work. */
export function joinHydratedMount(
  host: LazyHost,
  lastNode: (instance: TemplateInstance) => Node | null,
): boolean {
  let associated = false;
  if (observingRender) for (const entry of hydrating) {
    if (entry.element !== host && entry.i) for (const inst of entry.i) {
      let n: Node | null = inst.nodes[0] ?? null;
      const end = lastNode(inst);
      while (n) {
        if (inScope(host, n)) {
          associated = associateRenderTask(entry, host) || associated;
          break;
        }
        n = n === end ? null : n.nextSibling;
      }
    }
  }
  return associated;
}

/**
 * The hostless template that owns a block, if any.
 *
 * Every block passes here as it renders or hydrates, which arms the prefetch
 * triggers of the lazy regions it contains.
 */
export function blockOwner(meta: TemplateBlockMeta): TemplateMeta | undefined {
  if ((meta as TemplateMeta).lp && !armable.has(meta)) {
    armable.set(meta, undefined);
    regions(meta as TemplateMeta, (block, [, region, , trigger], url, styles) => {
      if (!trigger || trigger === 4 /* DEMAND */) return;
      (mapEntry(armable, block, () => []) as Armed[]).push([region as string, url, trigger, styles]);
    });
  }
  const triggered = armable.get(meta);
  if (triggered) arm(triggered);
  return owners.get(meta);
}

export function regions(
  template: TemplateMeta | undefined,
  visit: (
    block: TemplateBlockMeta,
    entry: CompiledConditionalMeta,
    url: string,
    styles?: readonly string[],
  ) => void,
  path?: string,
): void {
  const packs = template?.lp;
  if (packs) forEachBlock(template, block => {
    if (block.c) for (const cond of block.c) {
      const id = cond[1];
      const url = packs[id];
      if (url && (path === undefined || cond[0][1].some(ref => {
        const s = template.p![ref];
        const r = typeof s === 'string' ? s : s.join('.');
        return r === path || r.startsWith(path + '.');
      }))) visit(block, cond, url, template.lc?.[id]);
    }
  });
}

export function prefetchRegions(template: TemplateMeta | undefined, path?: string): void {
  regions(template, (_b, [, region], url, styles) => prefetch(region as string, url, styles), path);
}

function backgroundBlocked(region: string): boolean {
  return released.has(region)
    || !!(navigator as { connection?: { saveData?: boolean } }).connection?.saveData;
}

export function warmTemplatePack(
  region: string,
  url: string,
  styles?: readonly string[],
): void {
  if (!backgroundBlocked(region)) prefetch(region, url, styles, true);
}

function arm(list: readonly Armed[]): void {
  for (const armed of list) {
    const [region, url, trigger] = armed;
    const isIntent = trigger === 1 /* INTENT */;
    if (resolve(region) || (!isIntent && backgroundBlocked(region))) continue;
    if (isIntent && !listening) {
      listening = true;
      listen(document);
    }
    const key = isIntent ? region.split(':')[0] : trigger;
    mapEntry(queues, key, () => {
      const flush = (): void => flushQueue(key, true);
      let focused: Element | null | undefined = isIntent ? document.activeElement : null;
      while (focused && !focused.closest(key as string)) focused = focused.shadowRoot?.activeElement;
      if (trigger === 3 /* EAGER */) setTimeout(flush, 0);
      else if (!isIntent || focused) afterLoad(flush);
      return new Map();
    }).set(url, armed);
  }
}

export function watch(host: Element): void {
  if (queues.has(host.localName)) listen(host);
}

function listen(target: EventTarget): void {
  'pointerover,focusin,touchstart,pointerdown'.split(',').map(t => target.addEventListener(t, onIntent, LISTEN));
}

function onIntent(event: Event): void {
  for (const target of event.composedPath()) flushQueue((target as Element).localName);
}

function flushQueue(key: string | number, background?: boolean): void {
  const waiting = queues.get(key);
  if (!waiting) return;
  queues.delete(key);
  for (const [region, url, , styles] of waiting.values()) prefetch(region, url, styles, background);
}

function prefetch(
  region: string,
  url: string,
  styles?: readonly string[],
  background?: boolean,
): void {
  if ((document as { prerendering?: boolean }).prerendering) {
    document.addEventListener('prerenderingchange', () => prefetch(region, url, styles, background), { once: true });
  } else {
    load(region, url, background || document.readyState !== 'complete' ? 'low' : 'high', styles).catch(noop);
  }
}

export function opened(region: string, handle: LazyCondHandle, host?: LazyHost, url?: string): void {
  if (registered.has(region)) {
    mapEntry(views, region, () => new Set<WeakRef<LazyCondHandle>>()).add(new WeakRef(handle));
  }
  host?.dispatchEvent?.(lazyEvent<LazyLoadDetail>('lazyload', { region, url, recovered: failed.delete(handle) }));
}

export function disposed(): void {
  if (!releasing && views.size) {
    releasing = true;
    idle(releaseInactive);
  }
}

function releaseInactive(): void {
  releasing = false;
  const runtime = window.__webui;
  for (const [region, handles] of views) {
    for (const ref of handles) {
      const h = ref.deref();
      if (!(h?.[0].conds[h[1]] as TemplateInstance | undefined)?.meta) handles.delete(ref);
    }
    if (handles.size) continue;
    views.delete(region);
    const rec = registered.get(region);
    registered.delete(region);
    const tpl = rec && rec[1] === runtime?.inventoryEpoch ? runtime!.templates?.[region] : undefined;
    if (!tpl) continue;
    delete runtime!.templates![region];
    released.set(region, [rec![0], new WeakRef(tpl)]);
    writeBit(runtime!, rec![0], false);
  }
}

function writeBit(runtime: WebUIRuntimeGlobal, bit: number | undefined, set: boolean): void {
  if (bit !== undefined) {
    const i = (bit >> 2) ^ 1;
    const t = (runtime.inventory ?? '').padEnd((i | 1) + 1, '0');
    const m = 1 << (bit & 3);
    runtime.inventory = t.slice(0, i) + ((+('0x' + t[i]) & ~m) | (set ? m : 0)).toString(16) + t.slice(i + 1);
  }
}

function mismatch(url: string, region: string): never {
  unready.delete(url);
  terminal.add(loads.get(url)!);
  fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `${url} is not the template pack for lazy region "${region}". Serve packs from the same build as the page.`
      : 'Invalid.',
  );
}
