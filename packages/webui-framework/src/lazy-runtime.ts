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
export interface LazyCondHandle {
  readonly owner: TemplateInstance;
  readonly index: number;
  readonly r: string;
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
  return mapEntry(lazyHandles, owner, () => [])[index] ??= { owner, index, r };
}

interface Activation extends RenderTask {
  readonly element: LazyHost;
  i?: Set<TemplateInstance>;
}

/** In-flight lazy activations, keyed by the particular active region. */
const pending = new WeakMap<Element, Map<ActivationKey, Activation>>();
/** SSR-open fragments whose scripts can upgrade existing descendants. */
const hydrating = new Set<Activation>();
let hydratingLease: ReturnType<typeof setTimeout> | undefined;

function dropHydratingLease(): void {
  if (!hydratingLease) return;
  clearTimeout(hydratingLease);
  hydratingLease = undefined;
  const bag = window.__webui as ({ _sl?: number; _rb?: () => void } | undefined);
  if (bag?._sl && !--bag._sl) {
    delete bag._sl;
    bag._rb?.();
  }
}

function dropHydrating(entry: Activation): void {
  if (hydrating.delete(entry) && !hydrating.size) dropHydratingLease();
}
/** Terminal pack promises, pack errors, and failed activation handles. */
const terminal = new WeakSet<object>();
/** Owners already notified for a failure key (`host` for `lazyerror`, `notified` for global `reportError`). */
const notified = new WeakMap<object, WeakSet<object>>();
/** Intent, idle, and eager prefetch queues, keyed by owner tag (intent) or trigger code. */
const queues = new Map<string | number, Map<string, Armed>>();
let listening: boolean | undefined;
let releasing: boolean | undefined;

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
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `"${id}" does not belong to <${owner}>. Reload matching resources.`
        : `"${id}" != <${owner}>`,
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
  const bit = entry[0];
  const runtime = window.__webui ??= {};
  (runtime.templates ??= {})[id] = template;
  registered.set(id, [bit, runtime.inventoryEpoch]);
  writeBit(runtime, bit, true);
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
  let pack = loads.get(url);
  if (terminal.has(pack as object)) return pack!;
  if (!pack && (unready.has(url) || !resolve(region, undefined, true))) {
    // Transient failures drop from `loads` so the next activation can retry;
    // terminal failures stay cached as their rejected promise to avoid refetches.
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
export function installing(url: string): boolean {
  return loads.has(url) || unready.has(url);
}

/** Fetch and register a pack's missing templates; resolves once they can mount. */
async function install(region: string, url: string, priority: Priority): Promise<void> {
  const response = await fetch(resolveAsset(url), {
    priority, signal: AbortSignal.timeout?.(10_000),
  } as RequestInit);
  if (!response.ok) {
    if (response.status === 404 || response.status === 410) terminal.add(loads.get(url)!);
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `Lazy region pack ${url} failed with HTTP ${response.status}.`
        : `HTTP ${response.status}: ${url}`,
    );
  }
  const pack = await response.json() as TemplatePack;
  if (pack?.type !== 'webui-pack' || pack.version !== 1 || pack.fragment !== region) mismatch(url, region);
  const runtime = window.__webui ??= {};
  const epoch = runtime.inventoryEpoch;
  const registry = getTemplateRegistry();
  const templates = pack.templates;
  const stale = unready.get(url);
  let fresh: Record<string, TemplateMeta> | undefined;
  const freshIds = new Set<string>();
  if (templates) {
    for (const id in templates) {
      if (
        !stale?.has(id)
        && (registry?.[id] || revive(id) || window.__webuiRetainTemplate?.(id))
      ) continue;
      (fresh ??= {})[id] = templates[id];
      freshIds.add(id);
      if (priority === 'low') speculativeTemplates.add(templates[id]);
    }
  }
  unready.set(url, freshIds);
  const waits: PromiseLike<unknown>[] = [];
  if (fresh) {
    installTemplateRegistry();
    window.dispatchEvent(new CustomEvent(TEMPLATES_REGISTERED_EVENT, {
      detail: {
        templates: fresh,
        componentStyles: pack.componentStyles,
        waitUntil: (ready: PromiseLike<unknown>) => waits.push(ready),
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
  loads.delete(url);
}

function mismatch(url: string, region: string): never {
  unready.delete(url);
  terminal.add(loads.get(url)!);
  fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `${url} is not the template pack for lazy region "${region}". Serve packs from the same build as the page.`
      : `${url} != "${region}"`,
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
  return terminal.has(handle) || !!track(host, handle, () => {
    const region = handle.r;
    const meta = prepare && !(url && installing(url)) ? resolve(region, host.localName, !!url) : undefined;
    return meta && (!url || !loadScripts(region)?.catch(noop)) ? prepare!(meta) : url ? load(region, url, 'high', styles) : undefined;
  });
}

/** Load the scripts of a region whose templates arrived with its open body. */
export function hydrated(host: LazyHost, region: string, instance?: TemplateInstance): void {
  const active = track(host, region, () => loadScripts(region));
  if (!active) return;
  if (instance) (active.i ??= new Set()).add(instance);
  if (!hydrating.size && !hydratingLease) {
    const bag = window.__webui as ({ state?: unknown; _sl?: number } | undefined);
    if (bag?.state !== undefined) {
      bag._sl = (bag._sl ?? 0) + 1;
      hydratingLease = setTimeout(dropHydratingLease, 15_000);
      (hydratingLease as { unref?: () => void }).unref?.();
    }
  }
  hydrating.add(active);
}

/**
 * Record work that an active region waits for: a binding's activation, which
 * re-enters its host once loaded, or the scripts of a body that hydrated open.
 * A failure is reported unless a `lazyerror` listener handles it; terminal
 * failures are reported at most once per owner (and globally for uncanceled
 * fallback reporting) and never left in a retryable state.
 */
function dropPending(host: LazyHost, entries: Map<ActivationKey, Activation>, key: ActivationKey): void {
  entries.delete(key);
  if (!entries.size) pending.delete(host);
}

function track(
  host: LazyHost,
  key: ActivationKey,
  start: () => Promise<unknown> | undefined,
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
    dropHydrating(entry);
    const before = enterRenderTask(entry);
    try {
      const handle = typeof key === 'string' ? undefined : key;
      if (error) {
        const value = error.value;
        const box = loadScripts(handle ? handle.r : key as string, error) as ScriptFailure | undefined;
        const permanent = box ? !!box[1] : terminal.has(value as object);
        if (permanent && handle) terminal.add(handle);
        const seen = mapEntry(
          notified,
          (Object(value) === value ? value as object : box) ?? error,
          () => new WeakSet<object>(),
        );
        const once = (owner: object): boolean => !(permanent && seen.has(owner)) && !!seen.add(owner);
        if (
          once(host)
          && host.dispatchEvent(new CustomEvent('lazyerror', {
            bubbles: true, composed: true, cancelable: true, detail: { error: value },
          }))
          && once(notified)
        ) {
          (globalThis.reportError ?? console.error)(value);
        }
      } else if (handle && handle.owner.conds[handle.index] !== undefined) {
        host.$toggleCond(handle.owner, handle.index);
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
      dropHydrating(entry);
    } else if (!within(key.owner, root)) {
      continue;
    }
    dropPending(host, entries, key);
    cancelRenderTask(entry);
  }
}

/** Join upgrades inside an SSR-open fragment to its existing lazy work. */
export function joinHydratedMount(
  host: LazyHost,
  lastNode: (instance: TemplateInstance) => Node | null,
): boolean {
  if (!observingRender || !hydrating.size) return false;
  let associated = false;
  for (const entry of hydrating) {
    if (entry.element === host || !entry.i) continue;
    for (const instance of entry.i) {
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

/** Visit each lazy region whose condition a template or one of its local blocks contains. */
function regions(
  template: TemplateMeta | undefined,
  visit: (block: TemplateBlockMeta, entry: CompiledConditionalMeta, url: string, styles?: readonly string[]) => void,
): void {
  const packs = template?.lp;
  if (!packs) return;
  forEachBlock(template, block => {
    if (block.c) for (const cond of block.c) {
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
      const s = table![ref];
      const r = typeof s === 'string' ? s : s.join('.');
      return r.startsWith(path) && (r[path.length] ?? '.') === '.';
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
    const isIntent = trigger === 1 /* INTENT */;
    if (!isIntent && backgroundBlocked(region)) continue;
    if (isIntent && !listening) {
      listening = true;
      listen(document);
    }
    // Region identities start with their owner's tag.
    const key = isIntent ? region.slice(0, region.indexOf(':')) : trigger;
    let queue = queues.get(key);
    if (!queue) {
      queues.set(key, queue = new Map());
      const flush = (): void => flushQueue(key, true);
      let focused: Element | null | undefined = isIntent ? document.activeElement : null;
      while (focused && !focused.closest(key as string)) focused = focused.shadowRoot?.activeElement;
      if (trigger === 3 /* EAGER */) setTimeout(flush, 0);
      else if (!isIntent || focused) afterLoad(flush);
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
  for (const type of ['pointerover', 'focusin', 'touchstart', 'pointerdown']) {
    target.addEventListener(type, onIntent, LISTEN);
  }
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
      if (!(h?.owner.conds[h.index] as TemplateInstance | undefined)?.meta) handles.delete(ref);
    }
    if (handles.size) continue;
    views.delete(region);
    const record = registered.get(region);
    if (!record) continue;
    registered.delete(region);
    const [bit, epoch] = record;
    const template = runtime?.templates?.[region];
    // Template collection already reset this epoch's registry and inventory.
    if (!template || epoch !== runtime!.inventoryEpoch) continue;
    delete runtime!.templates![region];
    released.set(region, [bit, new WeakRef(template)]);
    writeBit(runtime!, bit, false);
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
