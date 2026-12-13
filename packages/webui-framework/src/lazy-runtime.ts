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
} from './template-registry.js';
import { TEMPLATES_REGISTERED_EVENT } from './template-events.js';
import { fail } from './fail.js';
import { resolveAsset } from './asset-base.js';
import { mergeInventoryBits } from './inventory-bits.js';
import { loadScripts, warnUnscriptedComponents } from './lazy-scripts.js';
import { afterLoad, idle, speculativeTemplates, waitForLoad } from './speculation.js';
import {
  associateRenderTask,
  cancelRenderTask,
  createWeakElementRefs,
  enterRenderTask,
  finishRenderTask,
  forEachWeakElement,
  inScope,
  leaveRenderTask,
  observingRender,
  queueRenderTask,
  trackWeakElement,
  untrackWeakElement,
  type RenderTask,
} from './render-completion.js';
import type { TemplateInstance } from './element/types.js';
import type { CompiledConditionalMeta, TemplateBlockMeta, TemplateMeta } from './template-types.js';

// A compile-time constant (see `lazy-entry.ts`): checks use the define
// expression itself so production builds drop development-only code.
declare const __WEBUI_DEV__: boolean;

/** Tiny activation handle allocated only for `<if lazy>` regions; ordinary `<if>` allocates none. */
export interface LazyCondHandle {
  readonly owner: TemplateInstance;
  readonly index: number;
  readonly region: string;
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

const INTENT = 1;
const EAGER = 3;
const DEMAND = 4;
const INTENT_EVENTS = ['pointerover', 'focusin', 'touchstart', 'pointerdown'];
const LISTEN = { capture: true, passive: true };
/** Matches the delivery request deadline. */
const PACK_TIMEOUT_MS = 10_000;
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
export function getLazyHandle(owner: TemplateInstance, index: number, region: string): LazyCondHandle {
  return mapEntry(lazyHandles, owner, () => [])[index] ??= { owner, index, region };
}

interface Activation extends RenderTask {
  readonly element: LazyHost;
  l?: Promise<void>;
  i?: Set<TemplateInstance>;
}

/** In-flight or retryable work, keyed by the particular active region. */
const pending = new WeakMap<Element, Map<ActivationKey, Activation>>();
/** SSR-open fragments whose scripts can upgrade existing descendants. */
const hydrating = new Set<Activation>();
/** Failed hosts are weakly held so an ancestor can retry affected descendants. */
const failed = createWeakElementRefs<LazyHost>();
/** Intent, idle, and eager prefetch queues, keyed by owner tag (intent) or trigger code. */
const queues = new Map<string | number, Map<string, Armed>>();
let listening = false;
let releasing = false;

/** Ensure hosts with in-flight lazy activations settle at the microtask checkpoint on disconnect. */
export function disconnectPending(host: LazyHost): void {
  if (pending.has(host)) {
    queueMicrotask(() => { if (!host.isConnected && pending.has(host)) host.$destroy?.(); });
  }
}

function forEachBlock(template: TemplateMeta, visit: (block: TemplateBlockMeta) => void): void {
  visit(template);
  const blocks = template.b;
  if (blocks) for (let i = 0; i < blocks.length; i++) visit(blocks[i]);
}

/** A loaded region or shared block, validated against its owner when given. */
export function resolve(id: string, owner?: string, mount?: boolean): TemplateMeta | undefined {
  // Only mounting revives a released region, before the template cache's weak
  // copy can mask it; lookups must not pin it again.
  const template = (mount ? revive(id) : undefined) ?? getTemplate(id);
  if (!template) return;
  if (owner !== undefined && (template.f !== id || template.o !== owner)) {
    fail(
      `Template fragment "${id}" does not belong to <${owner}>.` +
        (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? ' Reload matching resources.'
          : ''),
    );
  }
  if (!owners.has(template)) {
    forEachBlock(template, block => owners.set(block, template));
  }
  return template;
}

/** Reuse a released region template that is still alive instead of refetching it. */
function revive(id: string): TemplateMeta | undefined {
  const entry = released.get(id);
  if (!entry) return;
  released.delete(id);
  const template = entry[1].deref();
  if (!template) return;
  const runtime = window.__webui ??= {};
  (runtime.templates ??= {})[id] = template;
  registered.set(id, [entry[0], runtime.inventoryEpoch]);
  writeBit(runtime, entry[0], true);
  return template;
}

/**
 * Load a region's pack and the scripts of its custom elements in parallel.
 *
 * Every caller shares one pack request until it installs, and one load per
 * custom element. The raw pack path stays the key; only the request resolves
 * it against the asset base. In link builds `styles` names the stylesheets the
 * pack registers. A load starts them at its own priority beside the pack, and
 * a non-speculative load starts them even once the pack has installed, since
 * a speculative install before the window loaded left them for later; the
 * shared preload map deduplicates the requests.
 *
 * A bundler's `import()` takes no fetch priority, so a `low` load before the
 * window has loaded fetches only the pack and imports the scripts once it
 * has; the style runtime holds its stylesheets the same way. An activation starts
 * both at once, also when it joins such a load.
 */
export function load(
  region: string,
  url: string,
  priority: Priority = 'auto',
  styles?: readonly string[],
): Promise<unknown> {
  let scripts: Promise<unknown> | undefined;
  if (priority !== 'low' || !waitForLoad(() => { loadScripts(region)?.catch(noop); })) {
    scripts = loadScripts(region);
  }
  // An installing pack has published its templates before their definitions
  // and resources are ready, so every caller joins the in-flight load. A
  // failed install may have published templates whose resources never became ready.
  let pack = loads.get(url);
  if (!pack && (unready.has(url) || !resolve(region, undefined, true))) {
    // A stalled request must settle so the next activation can retry it.
    loads.set(url, pack = install(region, url, priority).finally(() => { loads.delete(url); }));
  }
  if (styles && (pack || priority !== 'low')) window.__webuiPreloadStyles?.(styles, priority);
  return Promise.all([pack, scripts]);
}

/** Whether a pack has not finished installing, so its region cannot mount yet. */
export function installing(url: string): boolean {
  return loads.has(url) || unready.has(url);
}

/** Fetch and register a pack's missing templates; resolves once they can mount. */
async function install(region: string, url: string, priority: Priority): Promise<void> {
  const response = await fetch(resolveAsset(url), {
    priority, signal: AbortSignal.timeout?.(PACK_TIMEOUT_MS),
  } as RequestInit);
  if (!response.ok) {
    fail(`Lazy region pack ${url} failed with HTTP ${response.status}.`);
  }
  const pack = await response.json() as TemplatePack;
  if (pack?.type !== 'webui-pack' || pack.version !== 1 || pack.fragment !== region) mismatch(url, region);
  const runtime = window.__webui ??= {};
  const epoch = runtime.inventoryEpoch;
  const registry = getTemplateRegistry();
  const templates = pack.templates ?? {};
  const stale = unready.get(url);
  let fresh: Record<string, TemplateMeta> | undefined;
  let freshIds: string[] | undefined;
  for (const id of Object.keys(templates)) {
    if (
      !stale?.has(id)
      && (registry?.[id] || revive(id) || window.__webuiRetainTemplate?.(id))
    ) continue;
    (fresh ??= {})[id] = templates[id];
    (freshIds ??= []).push(id);
    if (priority === 'low') speculativeTemplates.add(templates[id]);
  }
  unready.set(url, new Set(freshIds));
  const waits: PromiseLike<unknown>[] = [];
  if (fresh) {
    installTemplateRegistry();
    window.dispatchEvent(new CustomEvent(TEMPLATES_REGISTERED_EVENT, {
      detail: {
        templates: fresh,
        componentStyles: pack.componentStyles,
        waitUntil: (ready: PromiseLike<unknown>) => { waits.push(ready); },
      },
    }));
  }
  // Style preparation returns nothing while speculation waits for window load.
  const resources = window.__webuiPrepareResources?.(pack.required ?? [], priority);
  if (resources) waits.push(resources);
  // Join definition/style readiness once; neither waits for the other to start.
  if (waits.length) await Promise.all(waits);
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    if (fresh) warnUnscriptedComponents(region, fresh, hasPendingTemplateDefinition);
  }
  if (!resolve(region)) mismatch(url, region);
  if (fresh?.[region]) {
    registered.set(region, [pack.bits?.[region], epoch]);
  }
  // Collection invalidates the whole publication, including ordinary dependencies.
  if (epoch === runtime.inventoryEpoch) {
    runtime.inventory = mergeInventoryBits(runtime.inventory, pack.inventory);
    runtime.styleInventory = mergeInventoryBits(runtime.styleInventory, pack.styleInventory);
  }
  unready.delete(url);
}

function mismatch(url: string, region: string): never {
  fail(
    `${url} is not the template pack for lazy region "${region}".` +
      (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? ' Serve packs from the same build as the page.'
        : ''),
  );
}

/** Load an active region or wait for `prepare` once its template is ready; returns whether mounting waits. */
export function activate(
  host: LazyHost,
  handle: LazyCondHandle,
  url: string | undefined,
  styles?: readonly string[],
  prepare?: (meta: TemplateMeta) => Promise<unknown> | undefined,
): boolean {
  return !!track(host, handle, () => {
    const region = handle.region;
    if (prepare) {
      const meta = url && installing(url) ? undefined : resolve(region, host.localName, !!url);
      if (meta && (!url || !loadScripts(region)?.catch(noop))) return prepare(meta);
    }
    if (url) return load(region, url, 'high', styles);
  });
}

/** Load the scripts of a region whose templates arrived with its open body. */
export function hydrated(host: LazyHost, region: string, instance?: TemplateInstance): void {
  const active = track(host, region, () => loadScripts(region));
  if (!active) return;
  if (instance) (active.i ??= new Set()).add(instance);
  hydrating.add(active);
}

/**
 * Record work that an active region waits for: a binding's activation, which
 * re-enters its host once loaded, or the scripts of a body that hydrated open.
 * A failure is reported unless a `lazyerror` listener handles it.
 */
function track(
  host: LazyHost,
  key: ActivationKey,
  start: () => Promise<unknown> | undefined,
): Activation | undefined {
  const existing = pending.get(host)?.get(key);
  if (existing?.l) {
    queueRenderTask(existing);
    return existing;
  }
  const work = start();
  if (!work) return;
  const entries = mapEntry(pending, host, () => new Map<ActivationKey, Activation>());
  const entry: Activation = { element: host, i: existing?.i };
  entries.set(key, entry);
  queueRenderTask(entry);
  const settle = (body: () => void, failure?: { readonly value: unknown }): void => {
    const before = enterRenderTask(entry);
    try {
      body();
    } catch (thrown) {
      failure ??= { value: thrown };
      throw thrown;
    } finally {
      leaveRenderTask(before);
      finishRenderTask(entry, failure);
      forgetFailureIfRetried(host, entries);
    }
  };
  entry.l = work.then(() => {
    settle(() => {
      if (entries.get(key) === entry) {
        entries.delete(key);
        hydrating.delete(entry);
        if (typeof key !== 'string' && attached(key)) host.$toggleCond(key.owner, key.index);
      }
    });
  }, (error: unknown) => {
    if (entries.get(key) !== entry) {
      finishRenderTask(entry);
      throw error;
    }
    entry.l = undefined;
    hydrating.delete(entry);
    if (!failed[1].has(host)) trackWeakElement(failed, host, new WeakRef(host));
    settle(() => {
      if (host.dispatchEvent(new CustomEvent('lazyerror', {
        bubbles: true, composed: true, cancelable: true, detail: { error },
      }))) {
        (globalThis.reportError ?? console.error)(error);
      }
    }, { value: error });
    throw error;
  });
  entry.l.catch(noop);
  forgetFailureIfRetried(host, entries);
  return entry;
}

function forgetFailureIfRetried(host: LazyHost, entries: Map<ActivationKey, Activation>): void {
  if (pending.get(host) !== entries) return;
  if (failed[1].has(host)) {
    for (const entry of entries.values()) if (!entry.l) return;
    untrackWeakElement(failed, host);
  }
  if (!entries.size) pending.delete(host);
}

/** Retry previously failed active work within a requested completion scope. */
export function retryFailed(root: Element): void {
  forEachWeakElement(failed, host => {
    if (!host.isConnected || !inScope(host, root)) return;
    const entries = pending.get(host);
    if (!entries) return;
    for (const [key, entry] of entries) {
      if (entry.l) continue;
      if (typeof key === 'string') hydrated(host, key);
      else if (attached(key)) host.$toggleCond(key.owner, key.index);
      if (!entries.get(key)?.l) entries.delete(key);
    }
    forgetFailureIfRetried(host, entries);
  });
}

/** A closed region no longer belongs to completions that captured its load. */
export function cancelActivation(host: LazyHost, handle: LazyCondHandle | undefined): void {
  if (!handle) return;
  const entries = pending.get(host);
  const entry = entries?.get(handle);
  if (!entry) return;
  entries!.delete(handle);
  cancelRenderTask(entry);
  forgetFailureIfRetried(host, entries!);
}

function within(instance: TemplateInstance | undefined, root: TemplateInstance): boolean {
  for (; instance; instance = instance.parent) if (instance === root) return true;
  return false;
}

/** Forget activations owned by an instance before its bindings are disposed. */
export function disposeActivations(host: LazyHost, root: TemplateInstance): void {
  const entries = pending.get(host);
  if (!entries) return;
  for (const [key, entry] of entries) {
    if (typeof key === 'string') {
      const instances = entry.i;
      if (!instances) continue;
      for (const instance of instances) {
        if (within(instance, root)) instances.delete(instance);
      }
      if (instances.size) continue;
      hydrating.delete(entry);
    } else if (!within(key.owner, root)) {
      continue;
    }
    entries.delete(key);
    cancelRenderTask(entry);
  }
  forgetFailureIfRetried(host, entries);
}

/** Join upgrades inside an SSR-open fragment to its existing lazy work. */
export function joinHydratedMount(
  host: LazyHost,
  lastNode: (instance: TemplateInstance) => Node | null,
): boolean {
  if (!observingRender || !hydrating.size) return false;
  let associated = false;
  for (const entry of hydrating) {
    if (entry.element === host) continue;
    for (const instance of entry.i ?? []) {
      let node: Node | null = instance.nodes[0] ?? null;
      const end = lastNode(instance);
      while (node && !inScope(host, node)) node = node === end ? null : node.nextSibling;
      if (node) {
        associated = associateRenderTask(entry, host) || associated;
        break;
      }
    }
  }
  return associated;
}

/** Disposing an instance empties its slots, so a pack arriving later never mounts into it. */
function attached(handle: LazyCondHandle): boolean {
  return handle.owner.conds[handle.index] !== undefined;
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
      if (!trigger || trigger === DEMAND) return;
      (mapEntry(armable, block, () => []) as Armed[]).push([region as string, url, trigger, styles]);
    });
  }
  const triggered = armable.get(meta);
  if (triggered) arm(triggered);
  return owners.get(meta);
}

/** Visit each lazy region whose condition a template or one of its local blocks contains. */
function regions(
  template: TemplateMeta | undefined,
  visit: (block: TemplateBlockMeta, entry: CompiledConditionalMeta, url: string, styles?: readonly string[]) => void,
): void {
  const packs = template?.lp;
  if (!packs) return;
  forEachBlock(template, block => {
    for (const cond of block.c ?? []) {
      const url = packs[cond[1]];
      if (url) visit(block, cond, url, template.lc?.[cond[1]]);
    }
  });
}

/**
 * Prefetch the regions whose conditions a component's own template contains,
 * including demand regions, or only those whose condition reads `path` or a
 * path below it.
 */
export function prefetchRegions(template: TemplateMeta | undefined, path?: string): void {
  const table = template?.p;
  regions(template, (_block, [[, paths], region], url, styles) => {
    if (path === undefined || paths.some(ref => {
      const spec = table![ref];
      const read = typeof spec === 'string' ? spec : spec.join('.');
      return read.startsWith(path) && (read[path.length] ?? '.') === '.';
    })) prefetch(region as string, url, styles);
  });
}

function backgroundBlocked(region: string): boolean {
  return released.has(region)
    || !!(navigator as { connection?: { saveData?: boolean } }).connection?.saveData;
}

/**
 * Speculatively warm one eager or idle lazy region at low priority.
 * Honors Save-Data and released-region guards matching `arm()`, while allowing
 * resident regions through so `load()` can warm unloaded scripts without
 * refetching the pack.
 */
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
    if (resolve(region)) continue;
    const isIntent = trigger === INTENT;
    if (!isIntent && backgroundBlocked(region)) continue;
    if (isIntent && !listening) {
      listening = true;
      listen(document);
    }
    // Region identities start with their owner's tag.
    const key = isIntent ? region.split('::', 1)[0] : trigger;
    let queue = queues.get(key);
    if (!queue) {
      queues.set(key, queue = new Map());
      const flush = (): void => flushQueue(key, true);
      if (isIntent) {
        // Focus that entered the owner before anything listened, such as
        // autofocus, is no gesture, so it prefetches once the loaded page is
        // idle; a real event before then still prefetches at once.
        for (let focused: Element | null | undefined = document.activeElement; focused; focused = focused.shadowRoot?.activeElement) {
          if (focused.closest(key as string)) {
            afterLoad(flush);
            break;
          }
        }
      } else if (trigger === EAGER) {
        // Eager prefetch runs after the current hydration task; idle prefetch once the loaded page is idle.
        setTimeout(flush, 0);
      } else {
        afterLoad(flush);
      }
    }
    queue.set(url, armed);
  }
}

/**
 * Listen for intent on an owner host whose regions still wait for it.
 *
 * A move between two elements of one shadow tree stops its `pointerover` or
 * `focusin` path before that tree's host, so the document never hears it, but
 * an event that enters a host's subtree from outside always reaches the host.
 * The element calls this after a host mounts and after its structure changes,
 * since a block rendered later can arm regions; registering the same listener
 * again adds nothing. Once the owner's regions are prefetched, its listeners
 * find nothing to do.
 */
export function watch(host: Element): void {
  if (queues.has(host.localName)) listen(host);
}

function listen(target: EventTarget): void {
  for (const type of INTENT_EVENTS) target.addEventListener(type, onIntent, LISTEN);
}

/** Prefetch the waiting regions of every owner on the event path. */
function onIntent(event: Event): void {
  for (const target of event.composedPath()) flushQueue((target as Element).localName);
}

function flushQueue(key: string | number, background?: boolean): void {
  const waiting = queues.get(key);
  if (!waiting) return;
  queues.delete(key);
  for (const [region, url, , styles] of waiting.values()) prefetch(region, url, styles, background);
}

/**
 * Load a region speculatively, never while the page is prerendering.
 *
 * Background loads (eager, idle, and focus that predates the runtime) always
 * use low fetch priority. Intent and explicit prefetch stay low until the
 * window has loaded so they never compete with the critical path. Failures
 * are silent: activation reports them and retries.
 */
function prefetch(region: string, url: string, styles?: readonly string[], background?: boolean): void {
  if ((document as { prerendering?: boolean }).prerendering) {
    document.addEventListener('prerenderingchange', () => prefetch(region, url, styles, background), { once: true });
  } else {
    load(region, url, background || document.readyState !== 'complete' ? 'low' : 'high', styles).catch(noop);
  }
}

/** Remember a lazy handle that mounted a region this runtime registered. */
export function opened(region: string, handle: LazyCondHandle): void {
  if (!registered.has(region)) return;
  // A reopened handle may appear twice until the next idle check prunes closed ones.
  mapEntry(views, region, () => new Set<WeakRef<LazyCondHandle>>()).add(new WeakRef(handle));
}

/** After instances are removed, check at idle for regions no handle still shows. */
export function disposed(): void {
  if (releasing || !views.size) return;
  releasing = true;
  idle(releaseInactive);
}

/** Drop unmounted region templates; a reopened region revives or refetches them. */
function releaseInactive(): void {
  releasing = false;
  const runtime = window.__webui;
  for (const [region, handles] of views) {
    // Closing or disposing a view clears its slot from an active TemplateInstance.
    for (const ref of handles) {
      const h = ref.deref();
      const s = h?.owner.conds[h.index];
      if (!s || !('meta' in s)) handles.delete(ref);
    }
    if (handles.size) continue;
    views.delete(region);
    const record = registered.get(region);
    if (!record) continue;
    registered.delete(region);
    const template = runtime?.templates?.[region];
    // Template collection already reset this epoch's registry and inventory.
    if (!template || record[1] !== runtime!.inventoryEpoch) continue;
    delete runtime!.templates![region];
    released.set(region, [record[0], new WeakRef(template)]);
    writeBit(runtime!, record[0], false);
  }
}

/** Byte `bit >> 3` is two hex digits, high nibble first; bit 0 is the low nibble's 1. */
function writeBit(runtime: WebUIRuntimeGlobal, bit: number | undefined, set: boolean): void {
  if (bit === undefined) return;
  const index = (bit >> 2) ^ 1;
  const text = (runtime.inventory ?? '').padEnd((index | 1) + 1, '0');
  const digit = parseInt(text[index], 16);
  const mask = 1 << (bit & 3);
  runtime.inventory = text.slice(0, index) + (set ? digit | mask : digit & ~mask).toString(16) + text.slice(index + 1);
}
