// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  adoptPromotedComponentLinks,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  installComponentLinkStyles,
  isNativeOnlyComponentLink,
  isSettledNativeComponentLink,
  performanceNow,
  listenLink,
} from './link-styles.js';
import { setImportMapContent } from '../trusted-types-policy.js';
import { resolveAsset } from '../asset-base.js';
import { getTemplate } from '../template-registry.js';
import { catalogFor } from './style-catalog.js';
import type { ComponentStyleResource, DocumentCatalog } from './style-catalog.js';
export { isComponentStyleMarker, isComponentStyleResourceMarker } from './style-markers.js';

export {
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
} from './link-styles.js';
export {
  hasComponentStyleWork,
  hasRegisteredComponentStyleResource,
  prepareComponentStyles,
  registerComponentStyles,
  registerPreparedComponentStyles,
  requireComponentStyles,
  sameComponentStyleClosure,
  sameComponentStyleResource,
  validateComponentStylesRegistration,
} from './style-catalog.js';
export type { ComponentStyleResource, ComponentStyles } from './style-catalog.js';

// Guard the warning at its call site so production bundlers can remove it.
declare const __WEBUI_DEV__: boolean;

type LazyStyleFinalizer = (
  rootId: string,
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  host: HTMLElement,
  linkElements?: HTMLLinkElement[],
) => Promise<void> | undefined;

let lazySsrHook: ((
  node: Element,
  target: StyleTarget,
  state: TargetStyleState,
  catalog?: DocumentCatalog,
) => void) | undefined;

/** Enable lazy SSR style claiming before the lazy entry starts hydration. */
export function enableLazyComponentStyles(): void {
  const attr = 'data-webui-lazy-style';
  lazySsrHook = (node, target, state, catalog) => {
    if (catalog) {
      if (node.hasAttribute('data-ws')) {
        scanSsrMarkerElements(node.querySelectorAll(`[${attr}]`), catalog, state, target);
      }
      return;
    }
    if (node.getAttribute(attr) === null) return;
    // Conditional/repeat ranges are disposable; their CSS belongs to the
    // containing tree and must precede styles installed by later activations.
    const scope = markerScope(target);
    if (node.parentNode !== scope) scope.appendChild(node);
    node.removeAttribute(attr);
    state.markers = undefined;
  };
}

/** One ID, or a Set once a second distinct ID is added. */
type CompactIds = string | Set<string> | undefined;

/**
 * Style bookkeeping for one Document or ShadowRoot.
 *
 * The expanded record is used for targets that do more than install a single
 * resource under its own ID. Its ID collections remain strings until a second
 * distinct ID is added.
 */
interface TargetStyleState {
  /** Closure root IDs fully installed in this tree. */
  completed: CompactIds;
  /** Resource IDs installed in this tree, including bundle members. */
  installed: CompactIds;
  /** Cached direct resource markers; see {@link directResourceMarkers}. */
  markers: ResourceMarkerCache | undefined;
  /** SSR Module markers by resource ID, in document order. */
  moduleElements: Map<string, Element> | undefined;
}

/**
 * Stylesheet management for WebUI components.
 *
 * Three CSS strategies are supported:
 *
 * - **Link**: A fresh client Shadow root keeps the native links of a
 *   stylesheet's first mount in the Document and records whether that load is
 *   authorized. The next root to need the stylesheet promotes the authorized
 *   CSSOM once; later roots adopt that shared constructable sheet
 *   synchronously. Roots whose cascade includes other author styles promote
 *   every instance. Guarded native links remain the cold-load and failure path.
 *
 * - **Style**: Inline `<style>` tags inside each shadow template.
 *
 * - **Module**: Uses CSS Modules registered via Import Maps. During SSR, the
 *   handler emits a `<script type="importmap">{"imports":{"<tag>":"data:text/css,..."}}</script>`
 *   in each rendered component's light DOM. The browser registers the
 *   stylesheet globally under `<tag>` and automatically adopts it via
 *   `shadowrootadoptedstylesheets` on declarative shadow roots.
 *
 *   During SPA navigation, the router appends new importmap script tags to
 *   `<head>` via `templateStyles[]`. The framework uses
 *   `import(specifier, { with: { type: "css" } })` to retrieve the browser's
 *   registered CSSStyleSheet and adopts it onto the shadow root. This is a
 *   direct hash-map lookup in the browser's module registry - no DOM queries,
 *   no manual CSSStyleSheet construction.
 *
 * For light DOM components (no shadow root), Module mode injects a `<style>`
 * element in `<head>`, deduplicated by `headInjected`.
 */

/**
 * Cached anchor elements for one CSS tree's direct resource markers.
 *
 * `count` is the `childElementCount` observed when `markers` was last known to
 * be accurate. Every install we perform updates both fields, so the common case
 * — repeated closure installs into a head we are the only writer of — never
 * rescans. A count that no longer matches means somebody else mutated the tree,
 * and the scan is redone.
 */
interface ResourceMarkerCache {
  count: number;
  markers: Map<string, Element>;
}

/**
 * Module adoption bookkeeping for one CSS tree.
 *
 * Insertion order is the closure request order. An undefined value reserves
 * the slot before its sheet loads, even across overlapping closures.
 */
type ModuleAdoptionState = Map<string, CSSStyleSheet | undefined>;

type StyleTarget = Document | ShadowRoot;
type CssModule = { default: CSSStyleSheet };
type CssModuleLoader = (specifier: string) => Promise<CssModule>;

interface WebUIStyleGlobal {
  nonce?: string;
  styles?: string[];
  [key: string]: unknown;
}

// A string represents one resource installed by a closure with the same ID.
const targetStates = new WeakMap<StyleTarget, TargetStyleState | string>();
// Only streamed owners with lazy declarations can add late lazy SSR markers.
export const COMPONENT_LAZY_OWNER = 4;
const moduleLoadsByDocument = new WeakMap<Document, Map<string, Promise<CSSStyleSheet>>>();
const moduleAdoption = new WeakMap<StyleTarget, ModuleAdoptionState>();
const moduleImportsInstalled = new WeakMap<Document, Set<string>>();
const moduleImportsSeeded = new WeakSet<Document>();
// The specifier names an import map entry that `loadModule()` installs, never
// a module an application bundler can resolve.
const defaultCssModuleLoader: CssModuleLoader = (specifier) =>
  import(/* webpackIgnore: true */ /* @vite-ignore */ specifier, { with: { type: 'css' } });
let loadCssModule = defaultCssModuleLoader;

/** Override CSS module loading in unit tests. */
export function setCssModuleLoaderForTests(loader?: CssModuleLoader): void {
  loadCssModule = loader ?? defaultCssModuleLoader;
}

function isDocument(target: StyleTarget): target is Document {
  return target.nodeType === 9;
}

function owningDocument(target: StyleTarget): Document {
  return isDocument(target) ? target : target.ownerDocument;
}

function styleGlobal(owner: Document): WebUIStyleGlobal | undefined {
  const configured: WebUIStyleGlobal | undefined = owner.defaultView?.__webui;
  if (configured || owner !== globalThis.document || typeof window === 'undefined') {
    return configured;
  }
  return window.__webui;
}

/** Read the owning document's configured CSP nonce for dynamic resources. */
function readNonce(target: StyleTarget = document): string {
  const owner = owningDocument(target);
  const nonce = styleGlobal(owner)?.nonce;
  if (nonce) return nonce;
  const meta = owner.querySelector<HTMLMetaElement>('meta[name="webui-nonce"]');
  return meta?.content ?? '';
}

function hasCompactId(ids: CompactIds, id: string): boolean {
  return typeof ids === 'string' ? ids === id : ids !== undefined && ids.has(id);
}

function addCompactId(ids: CompactIds, id: string): string | Set<string> {
  if (ids === undefined || ids === id) return id;
  if (typeof ids === 'string') return new Set([ids, id]);
  ids.add(id);
  return ids;
}

/** Return a target's bookkeeping, claiming its SSR markers on first use. */
function targetStyleState(
  target: StyleTarget,
  catalog: DocumentCatalog,
  freshShadow = false,
): TargetStyleState {
  const existing = targetStates.get(target);
  if (existing !== undefined && typeof existing !== 'string') return existing;
  const state: TargetStyleState = {
    completed: existing,
    installed: existing,
    markers: undefined,
    moduleElements: undefined,
  };
  targetStates.set(target, state);
  if (existing !== undefined) return state;
  // A freshly attached, empty root cannot have parser-emitted style markers.
  if (freshShadow && !isDocument(target) && target.firstChild === null) return state;
  scanSsrMarkerElements(
    target.querySelectorAll('link[data-webui-resource],style[data-webui-resource]'),
    catalog, state, target,
  );
  return state;
}

function markResourceInstalled(
  state: TargetStyleState,
  id: string,
  resource: ComponentStyleResource,
): void {
  state.installed = addCompactId(state.installed, id);
  const members = resource.members;
  if (!members) return;
  for (let i = 0; i < members.length; i++) {
    state.installed = addCompactId(state.installed, members[i]);
  }
}

function isMatchingResourceMarker(
  candidate: Element,
  resource: ComponentStyleResource,
): boolean {
  const strategy = candidate.getAttribute('data-webui-strategy');
  if (strategy !== null && strategy !== resource.kind) return false;
  return resource.kind === 'link'
    ? candidate.localName === 'link'
    : candidate.localName === 'style';
}

function scanSsrMarkerElements(
  candidates: ArrayLike<Element>,
  catalog: DocumentCatalog,
  state: TargetStyleState,
  target: StyleTarget,
): void {
  for (let i = 0; i < candidates.length; i++) {
    const candidate = candidates[i];
    const id = candidate.getAttribute('data-webui-resource');
    if (id === null) continue;
    const resource = catalog.resources.get(id);
    if (!resource || !isMatchingResourceMarker(candidate, resource)) continue;
    if (lazySsrHook) {
      lazySsrHook(candidate, target, state);
      // Moving a direct child out of a live HTMLCollection shifts remaining indices.
      if (candidates[i] !== candidate) i--;
    }
    if (resource.kind !== 'module') {
      markResourceInstalled(state, id, resource);
      continue;
    }
    const moduleElements = state.moduleElements ??= new Map();
    if (!moduleElements.has(id)) moduleElements.set(id, candidate);
  }
}

/**
 * Claim compiler-emitted SSR styles before installing a component closure.
 *
 * The first call scans the complete CSS tree so definition order cannot make a
 * descendant install ahead of an active route root. Streaming route markers
 * arrive later, so their generated `<webui-route>` parent is rescanned when
 * that route host activates.
 */
function claimSsrComponentStyles(
  source: Element,
  target: StyleTarget,
  catalog: DocumentCatalog,
  flags: number,
): TargetStyleState {
  const lateScan = (flags & COMPONENT_LAZY_OWNER) !== 0 && targetStates.has(target)
    ? lazySsrHook : undefined;
  const state = targetStyleState(target, catalog, (flags & COMPONENT_ROOT_FRESH) !== 0);
  const route = source.parentElement;
  if (route?.localName === 'webui-route') {
    scanSsrMarkerElements(route.children, catalog, state, target);
  }
  lateScan?.(source, target, state, catalog);
  return state;
}

function markerScope(target: StyleTarget): Element | ShadowRoot {
  return isDocument(target) ? target.head : target;
}

/**
 * Anchor elements for the resources already present in a CSS tree.
 *
 * `installElements` uses these to insert new resources in closure order without
 * re-searching the tree per resource. The result is cached and kept current by
 * {@link appendResource}, because otherwise every closure install re-reads
 * `data-webui-resource` from every element in a head that we ourselves keep
 * growing — quadratic in the number of installed resources.
 */
function directResourceMarkers(
  target: StyleTarget,
  state: TargetStyleState,
  catalog: DocumentCatalog,
): Map<string, Element> | undefined {
  const scope = markerScope(target);
  const cached = state.markers;
  if (cached && cached.count === scope.childElementCount) {
    return cached.markers.size > 0 ? cached.markers : undefined;
  }
  if (!isDocument(target) && scope.childElementCount === 0) {
    // A fresh client root has nothing to anchor, and its template content
    // invalidates any count cached now, so keep no per-root cache.
    state.markers = undefined;
    return undefined;
  }
  const candidates = scope.children;
  const markers = new Map<string, Element>();
  for (let i = 0; i < candidates.length; i++) {
    const id = candidates[i].getAttribute('data-webui-resource');
    if (id === null) continue;
    const resource = catalog.resources.get(id);
    if (!resource || !isMatchingResourceMarker(candidates[i], resource)) continue;
    if (!markers.has(id)) markers.set(id, candidates[i]);
  }
  state.markers = { count: candidates.length, markers };
  return markers.size > 0 ? markers : undefined;
}

/** Keep the marker cache current for a resource element we just inserted. */
function noteMarkerInserted(state: TargetStyleState, id: string, element: Element): void {
  const cached = state.markers;
  if (!cached) return;
  // Exactly one element was inserted into the scanned scope, so the expected
  // child count advances by one without re-reading the live collection.
  cached.count++;
  if (!cached.markers.has(id)) cached.markers.set(id, element);
}

function appendLinkResource(
  owner: Document,
  parent: ParentNode,
  id: string,
  href: string,
  before: Element | null,
  media?: string,
): HTMLLinkElement {
  const link = owner.createElement('link');
  link.rel = 'stylesheet';
  link.href = href;
  if (media) {
    link.media = media;
    link.setAttribute('media', media);
  }
  link.setAttribute('data-webui-resource', id);
  link.setAttribute('data-webui-strategy', 'link');
  parent.insertBefore(link, before);
  return link;
}

function appendResource(
  target: StyleTarget,
  id: string,
  resource: ComponentStyleResource,
  before?: Element,
  linkMedia?: string,
): Element {
  const document = owningDocument(target);
  const parent: ParentNode = isDocument(target) ? target.head : target;
  if (resource.kind === 'link') {
    return appendLinkResource(
      document,
      parent,
      id,
      resolveAsset(resource.href, document, resource),
      before ?? null,
      linkMedia,
    );
  }
  if (resource.kind === 'style') {
    const style = document.createElement('style');
    const nonce = readNonce(target);
    if (nonce) style.nonce = nonce;
    style.textContent = resource.css;
    style.setAttribute('data-webui-resource', id);
    style.setAttribute('data-webui-strategy', 'style');
    parent.insertBefore(style, before ?? null);
    return style;
  }
  throw new Error(`[WebUI] Module resource "${id}" cannot be installed as an element.`);
}

/** Specifiers already emitted in an owning Document's SSR bootstrap payload. */
function seededModuleSpecifiers(owner: Document): Set<string> {
  let installedSpecifiers = moduleImportsInstalled.get(owner);
  if (!installedSpecifiers) {
    installedSpecifiers = new Set();
    moduleImportsInstalled.set(owner, installedSpecifiers);
  }
  if (moduleImportsSeeded.has(owner)) return installedSpecifiers;
  moduleImportsSeeded.add(owner);
  const styles = styleGlobal(owner)?.styles;
  if (!styles) return installedSpecifiers;
  for (let i = 0; i < styles.length; i++) {
    installedSpecifiers.add(styles[i]);
  }
  return installedSpecifiers;
}

/** Install one Module resource's import-map entry once per owning Document. */
function installModuleImportMap(
  target: StyleTarget,
  specifier: string,
  css: string,
): void {
  const owner = owningDocument(target);
  const installedSpecifiers = seededModuleSpecifiers(owner);
  if (installedSpecifiers.has(specifier)) return;

  const script = owner.createElement('script');
  script.type = 'importmap';
  const nonce = readNonce(target);
  if (nonce) script.nonce = nonce;
  setImportMapContent(script, specifier, css, owner.defaultView);
  owner.head.appendChild(script);
  installedSpecifiers.add(specifier);
}

function loadModule(
  target: StyleTarget,
  resource: { specifier: string; css: string },
): Promise<CSSStyleSheet> {
  const owner = owningDocument(target);
  const { specifier, css } = resource;
  let loads = moduleLoadsByDocument.get(owner);
  if (!loads) {
    loads = new Map();
    moduleLoadsByDocument.set(owner, loads);
  }
  const existing = loads.get(specifier);
  if (existing) return existing;

  installModuleImportMap(target, specifier, css);

  const promise = loadCssModule(specifier)
    .then((module: CssModule) => module.default);
  loads.set(specifier, promise);
  void promise.catch(() => {
    if (loads.get(specifier) === promise) loads.delete(specifier);
  });
  return promise;
}

function markClosureComplete(state: TargetStyleState, rootId: string): void {
  state.completed = addCompactId(state.completed, rootId);
}

const ROUTE_STYLE_TIMEOUT_MS = 3000;

interface RouteStyleDocumentState {
  active: boolean;
  activeRoots: readonly string[];
  permanentRoots: Set<string>;
  /** Lazy route-component roots keyed by host element identity. */
  dynamicHosts: Map<object, { rootId: string; ownerKey: string }>;
  /** Root IDs managed by route-style reconciliation. Only managed resources are disabled. */
  managedRoots: Set<string>;
}

const routeStyleDocumentStates = new WeakMap<Document, RouteStyleDocumentState>();

function routeOwnerKey(rootIds: readonly string[]): string {
  return rootIds.join('\0');
}

function routeStyleState(document: Document): RouteStyleDocumentState {
  let state = routeStyleDocumentStates.get(document);
  if (!state) {
    state = {
      active: false,
      activeRoots: [],
      permanentRoots: new Set(),
      dynamicHosts: new Map<object, { rootId: string; ownerKey: string }>(),
      managedRoots: new Set(),
    };
    routeStyleDocumentStates.set(document, state);
  }
  return state;
}

function isRouteContextHost(host: HTMLElement | undefined): boolean {
  for (let el = host?.parentElement ?? null; el; el = el.parentElement) {
    if (el.localName === 'webui-route') return true;
  }
  return false;
}

function documentOwnedRouteRootIds(rootIds: readonly string[]): readonly string[] {
  if (typeof window === 'undefined') return rootIds;
  const result: string[] = [];
  for (let i = 0; i < rootIds.length; i++) {
    const rootId = rootIds[i];
    let shadow = false;
    try {
      shadow = !!(getTemplate(rootId) as { sd?: boolean } | undefined)?.sd;
    } catch {
      // Missing template metadata must not block route-style readiness.
      shadow = false;
    }
    if (shadow) break; // shadow route boundary: descendants render inside shadow root
    result.push(rootId);
  }
  return result.length === rootIds.length ? rootIds : result;
}

function addRequiredLinkIds(
  required: Set<string>,
  catalog: DocumentCatalog,
  rootIds: Iterable<string>,
): void {
  for (const root of rootIds) {
    const closure = catalog.closures.get(root);
    if (!closure) continue;
    for (let i = 0; i < closure.length; i++) {
      const id = closure[i];
      const resource = catalog.resources.get(id);
      if (!resource || resource.kind !== 'link') continue;
      required.add(id);
      const members = resource.members;
      if (members) for (let m = 0; m < members.length; m++) required.add(members[m]);
    }
  }
}

function linkResourceRequired(
  catalog: DocumentCatalog,
  resourceId: string,
  requiredIds: ReadonlySet<string>,
): boolean {
  if (requiredIds.has(resourceId)) return true;
  const resource = catalog.resources.get(resourceId);
  const members = resource?.members;
  if (!members) return false;
  for (let i = 0; i < members.length; i++) {
    if (requiredIds.has(members[i])) return true;
  }
  return false;
}

function setRouteLinkActive(link: HTMLLinkElement, active: boolean): void {
  const sheet = link.sheet;
  if (active) {
    if (link.getAttribute('media') === 'not all') {
      link.media = 'all';
      link.setAttribute('media', 'all');
    }
    if (sheet) {
      if (sheet.disabled) sheet.disabled = false;
    } else if (link.disabled) {
      link.disabled = false;
    }
    return;
  }
  // Keep a preload (media="not all") non-applying without toggling link.disabled.
  if (link.getAttribute('media') === 'not all') {
    if (sheet && !sheet.disabled) sheet.disabled = true;
    return;
  }
  if (sheet) {
    if (!sheet.disabled) sheet.disabled = true;
  } else if (!link.disabled) {
    link.disabled = true;
  }
}

function reconcileRouteStyles(document: Document): void {
  const routeState = routeStyleDocumentStates.get(document);
  if (!routeState?.active) return;
  const catalog = catalogFor(document);
  const required = new Set<string>();
  addRequiredLinkIds(required, catalog, routeState.activeRoots);
  addRequiredLinkIds(required, catalog, routeState.permanentRoots);
  const currentOwnerKey = routeOwnerKey(routeState.activeRoots);
  for (const [host, entry] of routeState.dynamicHosts) {
    const connected = (host as { isConnected?: boolean }).isConnected;
    // Disconnected hosts were unmounted (real DOM). Also prune stale-owner entries
    // when connectedness is unknown (fake DOM) to avoid style bleed after route exit.
    // Keep explicitly-connected hosts (keep-alive mounts) across owner changes.
    if (connected === false || (connected !== true && entry.ownerKey !== currentOwnerKey)) {
      routeState.dynamicHosts.delete(host);
      continue;
    }
    addRequiredLinkIds(required, catalog, [entry.rootId]);
  }
  const managed = new Set<string>();
  addRequiredLinkIds(managed, catalog, routeState.managedRoots);
  const links = document.querySelectorAll<HTMLLinkElement>('link[data-webui-resource]');
  for (let i = 0; i < links.length; i++) {
    const link = links[i];
    const id = link.getAttribute('data-webui-resource');
    if (!id) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind !== 'link') continue;
    const isRequired = linkResourceRequired(catalog, id, required);
    if (!isRequired && !linkResourceRequired(catalog, id, managed)) continue;
    setRouteLinkActive(link, isRequired);
  }
}

function scheduleDisconnectedRouteHostPrune(document: Document, host: object): void {
  queueMicrotask(() => {
    const routeState = routeStyleDocumentStates.get(document);
    if (!routeState) return;
    const entry = routeState.dynamicHosts.get(host);
    if (!entry) return;
    const connected = (host as { isConnected?: boolean }).isConnected;
    if (connected !== false) return;
    routeState.dynamicHosts.delete(host);
    if (routeState.active) reconcileRouteStyles(document);
  });
}

function recordRouteStyleMount(
  document: Document,
  host: HTMLElement,
  rootId: string,
): void {
  const inRoute = isRouteContextHost(host);
  const state = routeStyleState(document);
  state.managedRoots.add(rootId);
  // Opportunistic prune: drop hosts already confirmed disconnected.
  for (const [entryHost] of state.dynamicHosts) {
    if ((entryHost as { isConnected?: boolean }).isConnected === false) {
      state.dynamicHosts.delete(entryHost);
    }
  }
  if (inRoute) {
    const ownerKey = state.active ? routeOwnerKey(state.activeRoots) : '';
    const existing = state.dynamicHosts.get(host);
    if (existing && existing.rootId === rootId && existing.ownerKey === ownerKey) return;
    state.dynamicHosts.set(host, { rootId, ownerKey });
    scheduleDisconnectedRouteHostPrune(document, host);
    if (state.active) reconcileRouteStyles(document);
    return;
  }
  if (!state.permanentRoots.has(rootId)) {
    state.permanentRoots.add(rootId);
    if (state.active) reconcileRouteStyles(document);
  }
}

export interface PrepareRouteStylesOptions {
  signal?: AbortSignal;
  timeoutMs?: number;
}

function resolveRouteStyleTimeoutMs(options?: PrepareRouteStylesOptions): number {
  const ms = options?.timeoutMs;
  if (typeof ms !== 'number' || !Number.isFinite(ms) || ms < 0) return ROUTE_STYLE_TIMEOUT_MS;
  return ms;
}

const settledRouteLinks = new WeakSet<HTMLLinkElement>();

function isSettledRouteLink(link: HTMLLinkElement): boolean {
  return settledRouteLinks.has(link) || link.sheet !== null;
}

function waitForRouteLinks(
  links: readonly HTMLLinkElement[],
  signal: AbortSignal | undefined,
  timeoutMs: number,
): Promise<boolean> {
  if (signal?.aborted) return Promise.resolve(false);

  return new Promise<boolean>((resolve) => {
    let remaining = 0;
    let done = false;
    let timer: ReturnType<typeof globalThis.setTimeout> | undefined;
    const handlers: Array<[HTMLLinkElement, () => void]> = [];

    const finish = (result: boolean, settleRemaining = false): void => {
      if (done) return;
      done = true;
      if (timer !== undefined) globalThis.clearTimeout(timer);
      if (signal) signal.removeEventListener('abort', onAbort);
      for (let i = 0; i < handlers.length; i++) {
        const [link, handler] = handlers[i];
        link.removeEventListener('load', handler);
        link.removeEventListener('error', handler);
        if (settleRemaining) settledRouteLinks.add(link);
      }
      resolve(result);
    };

    const onAbort = (): void => {
      finish(false);
    };

    if (signal) {
      signal.addEventListener('abort', onAbort, { once: true });
      if (signal.aborted) {
        finish(false);
        return;
      }
    }

    for (let i = 0; i < links.length; i++) {
      const link = links[i];
      if (isSettledRouteLink(link)) continue;
      remaining += 1;
      const onLoadOrError = (): void => {
        link.removeEventListener('load', onLoadOrError);
        link.removeEventListener('error', onLoadOrError);
        settledRouteLinks.add(link);
        remaining -= 1;
        if (remaining <= 0) finish(!signal?.aborted);
      };
      handlers.push([link, onLoadOrError]);
      link.addEventListener('load', onLoadOrError, { once: true });
      link.addEventListener('error', onLoadOrError, { once: true });
    }

    if (remaining === 0) {
      finish(!signal?.aborted);
      return;
    }

    if (timeoutMs <= 0) {
      // Mark unsettled links as settled to avoid repeated waits for links whose
      // error/load already fired before listeners were attached.
      finish(!signal?.aborted, true);
      return;
    }

    timer = globalThis.setTimeout(() => {
      // Bounded timeout: don't deadlock navigation. Mark remaining as settled to
      // avoid re-waiting the same failed/slow links on every revisit.
      finish(!signal?.aborted, true);
    }, timeoutMs);
  });
}

/** @internal */
export function prepareRouteStyles(
  rootIds: readonly string[],
  options?: PrepareRouteStylesOptions,
): Promise<boolean> | boolean {
  if (typeof document === 'undefined') return true;
  const signal = options?.signal;
  if (signal?.aborted) return false;

  const docRootIds = documentOwnedRouteRootIds(rootIds);
  const routeState = routeStyleState(document);
  for (let i = 0; i < docRootIds.length; i++) routeState.managedRoots.add(docRootIds[i]);
  if (docRootIds.length === 0) return !signal?.aborted;

  const catalog = catalogFor(document);
  const state = targetStyleState(document, catalog);
  const markers = directResourceMarkers(document, state, catalog);

  const existingById = new Map<string, HTMLLinkElement>();
  const existingLinks = document.querySelectorAll<HTMLLinkElement>('link[data-webui-resource]');
  for (let i = 0; i < existingLinks.length; i++) {
    const link = existingLinks[i];
    const id = link.getAttribute('data-webui-resource');
    if (!id) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind !== 'link') continue;
    if (!existingById.has(id)) existingById.set(id, link);
  }

  const coveredByExistingBundle = new Map<string, HTMLLinkElement>();
  for (const [id, link] of existingById) {
    const resource = catalog.resources.get(id);
    const members = resource?.members;
    if (!members) continue;
    for (let m = 0; m < members.length; m++) {
      if (!coveredByExistingBundle.has(members[m])) coveredByExistingBundle.set(members[m], link);
    }
  }

  const needed: string[] = [];
  const seen = new Set<string>();
  for (let r = 0; r < docRootIds.length; r++) {
    const closure = catalog.closures.get(docRootIds[r]);
    if (!closure) continue;
    for (let i = 0; i < closure.length; i++) {
      const id = closure[i];
      if (seen.has(id)) continue;
      const resource = catalog.resources.get(id);
      if (!resource || resource.kind !== 'link') continue;
      seen.add(id);
      needed.push(id);
    }
  }

  const anchorForIndex = (index: number): Element | null => {
    for (let j = index + 1; j < needed.length; j++) {
      const nextId = needed[j];
      const existing =
        (markers?.get(nextId) as HTMLLinkElement | undefined) ??
        existingById.get(nextId) ??
        coveredByExistingBundle.get(nextId);
      if (existing?.parentNode) return existing;
    }
    return null;
  };

  const pending: HTMLLinkElement[] = [];
  const pendingSet = new Set<HTMLLinkElement>();
  for (let i = 0; i < needed.length; i++) {
    if (signal?.aborted) return false;
    const id = needed[i];
    let link = (markers?.get(id) as HTMLLinkElement | undefined) ?? existingById.get(id);
    if (!link) {
      const covering = coveredByExistingBundle.get(id);
      if (covering) {
        link = covering;
      } else {
        const resource = catalog.resources.get(id);
        if (!resource || resource.kind !== 'link') continue;
        link = appendLinkResource(
          document,
          document.head,
          id,
          resolveAsset(resource.href, document, resource),
          anchorForIndex(i),
          'not all',
        );
        existingById.set(id, link);
        const members = resource.members;
        if (members) {
          for (let m = 0; m < members.length; m++) {
            if (!coveredByExistingBundle.has(members[m])) coveredByExistingBundle.set(members[m], link);
          }
        }
        const wrapper = state.markers;
        if (wrapper && !wrapper.markers.has(id)) {
          wrapper.count++;
          wrapper.markers.set(id, link);
        }
      }
    }

    if (!link) continue;
    if (!isSettledRouteLink(link) && !pendingSet.has(link)) {
      if (link.disabled) {
        link.disabled = false;
        link.media = 'not all';
        link.setAttribute('media', 'not all');
      }
      pendingSet.add(link);
      pending.push(link);
    }
  }

  if (pending.length === 0) return !signal?.aborted;
  return waitForRouteLinks(pending, signal, resolveRouteStyleTimeoutMs(options));
}

/** @internal */
export function activateRouteStyles(rootIds: readonly string[]): void {
  if (typeof document === 'undefined') return;
  const state = routeStyleState(document);
  const docRootIds = documentOwnedRouteRootIds(rootIds);
  state.active = true;
  state.activeRoots = docRootIds;
  const ownerKey = routeOwnerKey(docRootIds);
  for (const entry of state.dynamicHosts.values()) {
    if (entry.ownerKey === '') entry.ownerKey = ownerKey;
  }
  for (let i = 0; i < docRootIds.length; i++) state.managedRoots.add(docRootIds[i]);
  // Reconcile required/managed route styles. Dynamic roots are tracked per host
  // so connected keep-alive hosts survive owner changes, while disconnected
  // hosts are pruned during reconciliation.
  reconcileRouteStyles(document);
}

function installElementRange(
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  start: number,
  end: number,
  before: Element | undefined,
  linkElements: HTMLLinkElement[],
  linkOnly = false,
  linkMedia?: string,
): void {
  for (let i = start; i < end; i++) {
    const id = closure[i];
    if (hasCompactId(state.installed, id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind === 'module') continue;
    if (linkOnly && resource.kind !== 'link') continue;
    const element = appendResource(target, id, resource, before, linkMedia);
    noteMarkerInserted(state, id, element);
    if (resource.kind === 'link') {
      linkElements.push(element as HTMLLinkElement);
    }
    markResourceInstalled(state, id, resource);
  }
}

/**
 * Warn when a closure asks for an order the tree has already contradicted.
 *
 * Resources are installed once and shared, so the first closure to run fixes
 * their relative order. A later closure that wants the opposite order gets
 * silently ignored — its rules cascade the wrong way with no signal. Detect it
 * by checking that every anchor we found still appears in closure order.
 */
function warnOnContradictoryOrder(
  rootId: string,
  closure: readonly string[],
  markers: Map<string, Element>,
): void {
  let previousId: string | undefined;
  let previous: Element | undefined;
  for (let i = 0; i < closure.length; i++) {
    const marker = markers.get(closure[i]);
    if (!marker) continue;
    if (
      previous &&
      typeof previous.compareDocumentPosition === 'function' &&
      // Bit 4 is DOCUMENT_POSITION_FOLLOWING: `marker` comes after `previous`,
      // which is what closure order requires.
      (previous.compareDocumentPosition(marker) & 4) === 0
    ) {
      console.warn(
        `[WebUI] Closure "${rootId}" wants "${previousId}" before "${closure[i]}", but they are already installed in the opposite order. The first closure to install decides, so these rules cascade against this closure's intent.`,
      );
      return;
    }
    previousId = closure[i];
    previous = marker;
  }
}

function installElements(
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  markers: Map<string, Element> | undefined,
  rootId: string,
  linkElements: HTMLLinkElement[],
  linkOnly = false,
  linkMedia?: string,
): void {
  // Existing markers delimit ranges that can be inserted in closure order
  // without searching the target again for every resource.
  let segmentEnd = closure.length;
  let before: Element | undefined;
  if (markers) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnOnContradictoryOrder(rootId, closure, markers);
    }
    for (let i = closure.length - 1; i >= 0; i--) {
      const marker = markers.get(closure[i]);
      if (!marker) continue;
      installElementRange(
        target,
        catalog,
        closure,
        state,
        i + 1,
        segmentEnd,
        before,
        linkElements,
        linkOnly,
        linkMedia,
      );
      const resource = catalog.resources.get(closure[i]);
      if (resource && resource.kind !== 'module') {
        markResourceInstalled(state, closure[i], resource);
      }
      if (resource?.kind === 'link' && (marker as Element).localName === 'link') {
        const link = marker as HTMLLinkElement;
        if (link.getAttribute('media') === 'not all' && isDocument(target)) {
          const routeState = routeStyleDocumentStates.get(target);
          if (!routeState?.active) {
            link.media = 'all';
            link.setAttribute('media', 'all');
          }
        }
      }
      before = marker;
      segmentEnd = i;
    }
  }
  installElementRange(
    target,
    catalog,
    closure,
    state,
    0,
    segmentEnd,
    before,
    linkElements,
    linkOnly,
    linkMedia,
  );
}

/**
 * Adopt shared sheets for every Link resource a ShadowRoot closure still needs.
 *
 * Applies only when earlier roots mounted all of them and each shared sheet
 * exists or can be promoted from a loaded link. Any other pending element
 * resource keeps the native install path, so cascade order and the native-link
 * fallback stay exactly as they were.
 */
function adoptPromotedLinkClosure(
  target: ShadowRoot,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  flags: number,
): boolean {
  let ids: string[] | undefined;
  let hrefs: string[] | undefined;
  let covered: Set<string> | undefined;
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
    if (hasCompactId(state.installed, id) || covered?.has(id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind === 'module') continue;
    if (resource.kind !== 'link') return false;
    (ids ??= []).push(id);
    (hrefs ??= []).push(resolveAsset(resource.href, target.ownerDocument, resource));
    // Mirror installElementRange: a bundle's members count as installed for
    // the rest of this closure.
    const members = resource.members;
    if (!members) continue;
    covered ??= new Set();
    for (let m = 0; m < members.length; m++) covered.add(members[m]);
  }
  if (!ids || !hrefs || !adoptPromotedComponentLinks(target, hrefs, flags)) return false;
  for (let i = 0; i < ids.length; i++) {
    const resource = catalog.resources.get(ids[i]);
    if (resource) markResourceInstalled(state, ids[i], resource);
  }
  return true;
}

function moduleAdoptionState(target: StyleTarget): ModuleAdoptionState {
  let state = moduleAdoption.get(target);
  if (!state) {
    state = new Map();
    moduleAdoption.set(target, state);
  }
  return state;
}

/** Reserve a stored-order slot before the module load starts. */
function reserveModuleSlot(target: StyleTarget, id: string): void {
  const state = moduleAdoptionState(target);
  if (!state.has(id)) state.set(id, undefined);
}

/**
 * Rewrite `adoptedStyleSheets` so framework sheets follow reserved order.
 *
 * Sheets adopted by application code keep their relative order ahead of the
 * framework's, matching the append-only behavior of a single closure install.
 * The array is only assigned when it actually changes, since assignment
 * invalidates style for the whole tree.
 */
function applyModuleOrder(target: StyleTarget, state: ModuleAdoptionState): void {
  const adopted = target.adoptedStyleSheets;
  const owned = new Set(state.values());
  const next: CSSStyleSheet[] = [];
  for (let i = 0; i < adopted.length; i++) {
    if (!owned.has(adopted[i])) next.push(adopted[i]);
  }
  for (const sheet of owned) {
    if (sheet) next.push(sheet);
  }
  if (next.length === adopted.length && next.every((sheet, i) => sheet === adopted[i])) {
    return;
  }
  target.adoptedStyleSheets = next;
}

function commitModules(
  target: StyleTarget,
  ids: readonly string[],
  sheets: readonly CSSStyleSheet[],
  styleState: TargetStyleState,
): void {
  const state = moduleAdoptionState(target);
  const catalog = catalogFor(owningDocument(target));
  for (let i = 0; i < sheets.length; i++) {
    state.set(ids[i], sheets[i]);
  }
  applyModuleOrder(target, state);
  const markers = styleState.moduleElements;
  for (let i = 0; i < sheets.length; i++) {
    const id = ids[i];
    const resource = catalog.resources.get(id);
    if (resource) markResourceInstalled(styleState, id, resource);
    else styleState.installed = addCompactId(styleState.installed, id);
    // Drop the element reference with the node so an adopted fallback does not
    // stay reachable for the lifetime of the CSS tree.
    const marker = markers?.get(id);
    if (marker) {
      marker.remove();
      markers?.delete(id);
    }
  }
  if (markers?.size === 0) styleState.moduleElements = undefined;
}

async function finishModuleLoads(
  target: StyleTarget,
  rootId: string | undefined,
  ids: readonly string[],
  loads: readonly Promise<CSSStyleSheet>[],
  styleState: TargetStyleState,
): Promise<void> {
  const sheets: CSSStyleSheet[] = [];
  try {
    // Loads are already in flight; awaiting them in closure order preserves
    // the successful prefix when a later resource rejects.
    for (let i = 0; i < loads.length; i++) {
      sheets.push(await loads[i]);
    }
  } catch (error) {
    if (sheets.length > 0) {
      commitModules(target, ids, sheets, styleState);
    }
    throw error;
  }
  commitModules(target, ids, sheets, styleState);
  if (rootId !== undefined) markClosureComplete(styleState, rootId);
}

/**
 * Install one root's ordered style closure into a Document or ShadowRoot.
 *
 * Link and Style resources complete synchronously and return undefined. Module
 * resources return a promise that rejects on import failure; failed pending
 * entries are removed for retry.
 *
 * For a ShadowRoot with a `host`, Link resources an earlier root already
 * mounted are shared as constructable sheets instead of per-root links.
 *
 * Failure policy — the two outcomes are deliberately different:
 *
 * - **An unknown `rootId` returns quietly.** A component with no CSS has no
 *   closure at all, and every mounting host calls this unconditionally, so a
 *   missing closure is the normal "nothing to install" answer, not an error.
 * - **A known closure naming an unknown resource throws.** The compiler emits
 *   closures and resources together, so a closure that references an ID the
 *   catalog does not define means the payload was truncated or mismatched.
 *   Rendering on would leave the component visibly unstyled with no signal.
 */
export function installComponentStyles(
  rootId: string,
  target: StyleTarget,
  host?: HTMLElement,
): Promise<void> | undefined {
  return installStyles(rootId, target, host, 0);
}

/**
 * Claim SSR styles and install a mounting component's closure. `flags` combines
 * {@link COMPONENT_LINKS_EAGER} and {@link COMPONENT_ROOT_FRESH}.
 */
export function installMountedComponentStyles(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement,
  flags: number,
): Promise<void> | undefined {
  return installStyles(rootId, target, host, flags, true);
}

/** Kept outside the general runtime adapter so non-lazy pages omit readiness code. */
export function installLazyComponentStyles(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement,
): Promise<void> | undefined {
  return installStyles(rootId, target, host, 0, false, finishLazyStyles);
}

function finishLazyStyles(
  rootId: string,
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  host: HTMLElement,
  linkElements?: HTMLLinkElement[],
): Promise<void> | undefined {
  let markers: Map<string, Element> | undefined;
  let pending: Promise<void>[] | undefined;
  for (const id of closure) {
    const resource = catalog.resources.get(id);
    if (resource?.kind !== 'link') continue;
    const link = (markers ??= directResourceMarkers(target, state, catalog))
      ?.get(id) as HTMLLinkElement | undefined;
    if (!link || link.disabled || link.sheet) continue;
    (pending ??= []).push(new Promise<void>((resolve, reject) => {
      const settled: EventListener = event => {
        listenLink(link, settled, true);
        if (event.type === 'load') return resolve();
        link.remove();
        state.markers = state.completed = undefined;
        const installed = state.installed;
        if (typeof installed === 'string') {
          state.installed = undefined;
        } else if (installed) {
          installed.delete(id);
          resource.members?.forEach(m => installed.delete(m));
        }
        reject(new Error(`[WebUI] Stylesheet failed to load: ${link.href}`));
      };
      listenLink(link, settled);
    }));
  }
  const finish = (): void => {
    if (isDocument(target)) {
      const routeState = routeStyleDocumentStates.get(target);
      if (routeState?.active) {
        reconcileRouteStyles(target);
      } else {
        // Activate non-applying preloads for non-route lazy installs.
        for (let i = 0; i < closure.length; i++) {
          const closureId = closure[i];
          const resource = catalog.resources.get(closureId);
          if (resource?.kind !== 'link') continue;
          const link = (markers ?? directResourceMarkers(target, state, catalog))
            ?.get(closureId) as HTMLLinkElement | undefined;
          if (link && link.media === 'not all') {
            link.media = 'all';
            link.setAttribute('media', 'all');
          }
        }
      }
    } else if (linkElements?.length) {
      installComponentLinkStyles(host, target, linkElements, COMPONENT_LINKS_EAGER | COMPONENT_LINKS_APPEND);
    }
    markClosureComplete(state, rootId);
  };
  return pending ? Promise.all(pending).then(finish) : (finish(), undefined);
}

/** Install the only resource in a fresh ShadowRoot, avoiding a record when possible. */
function tryInstallFreshStyle(
  rootId: string,
  id: string,
  target: ShadowRoot,
  host: HTMLElement,
  resource: ComponentStyleResource,
  flags: number,
): boolean {
  let unsettledLink: HTMLLinkElement | undefined;
  if (resource.kind === 'style') {
    appendResource(target, id, resource);
  } else if (resource.kind === 'link' && !resource.members) {
    const owner = target.ownerDocument;
    const href = resolveAsset(resource.href, owner, resource);
    if (!isNativeOnlyComponentLink(owner, href)) return false;
    const link = appendLinkResource(owner, target, id, href, null);
    if (!isSettledNativeComponentLink(link, href)) unsettledLink = link;
  } else {
    return false;
  }
  if (rootId === id && !resource.members && !unsettledLink) {
    targetStates.set(target, rootId);
  } else {
    const state: TargetStyleState = {
      completed: undefined,
      installed: undefined,
      markers: undefined,
      moduleElements: undefined,
    };
    markResourceInstalled(state, id, resource);
    // The guard can call author code. Publish the installed resource first.
    targetStates.set(target, state);
    if (unsettledLink) installComponentLinkStyles(host, target, [unsettledLink], flags);
    markClosureComplete(state, rootId);
  }
  return true;
}

function installStyles(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement | undefined,
  flags: number,
  mounting = false,
  onLazy?: LazyStyleFinalizer,
): Promise<void> | undefined {
  const catalog = catalogFor(owningDocument(target));
  const closure = catalog.closures.get(rootId);
  if (isDocument(target) && host) recordRouteStyleMount(target, host, rootId);
  if (mounting && host && (flags & COMPONENT_ROOT_FRESH) !== 0 &&
      closure?.length === 1 && !isDocument(target) &&
      target.firstChild === null && host.parentElement?.localName !== 'webui-route' &&
      !targetStates.has(target)) {
    const id = closure[0];
    const resource = catalog.resources.get(id);
    if (resource && tryInstallFreshStyle(rootId, id, target, host, resource, flags)) {
      return undefined;
    }
  }
  const claimed = mounting && host && catalog.resources.size !== 0
    ? claimSsrComponentStyles(host, target, catalog, flags)
    : undefined;
  // An empty own closure can still need SSR Module resources from its CSS tree.
  if (!closure || (mounting && closure.length === 0 && catalog.resources.size === 0)) return undefined;
  const state = claimed ?? targetStyleState(target, catalog);
  if (hasCompactId(state.completed, rootId)) return undefined;

  let hasElementWork = false;
  let hasClosureModuleWork = false;
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
    if (hasCompactId(state.installed, id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource) {
      throw new Error(`[WebUI] Missing component style resource "${id}" for closure "${rootId}".`);
    }
    if (resource.kind === 'module') {
      hasClosureModuleWork = true;
    } else {
      hasElementWork = true;
    }
  }

  let hasSsrModuleWork = false;
  const ssrModules = state.moduleElements;
  if (ssrModules) {
    for (const id of ssrModules.keys()) {
      if (!hasCompactId(state.installed, id)) {
        hasSsrModuleWork = true;
        break;
      }
    }
  }

  let linkElements: HTMLLinkElement[] | undefined;
  if (hasElementWork) {
    const markers = onLazy
      ? undefined
      : directResourceMarkers(target, state, catalog);
    // Existing markers anchor native insertion order, so only an unmarked
    // root may replace its links with shared sheets.
    const adopted =
      !onLazy &&
      host !== undefined &&
      !isDocument(target) &&
      markers === undefined &&
      adoptPromotedLinkClosure(target, catalog, closure, state, flags);
    if (!adopted) {
      linkElements = [];
      const linkStartedAt = performanceNow();
      installElements(
        target,
        catalog,
        closure,
        state,
        markers,
        rootId,
        linkElements,
        false,
        isDocument(target) && onLazy ? 'not all' : undefined,
      );
      if (host && !isDocument(target) && !onLazy) {
        installComponentLinkStyles(host, target, linkElements, flags, linkStartedAt);
      }
    }
  }

  let moduleIds: string[] | undefined;
  let moduleLoads: Promise<CSSStyleSheet>[] | undefined;
  if (hasClosureModuleWork || hasSsrModuleWork) {
    let queuedModules: Set<string> | undefined;
    const queueModule = (id: string, resource: { specifier: string; css: string }): void => {
      if (!moduleIds || !moduleLoads || !queuedModules) {
        moduleIds = [];
        moduleLoads = [];
        queuedModules = new Set();
      }
      reserveModuleSlot(target, id);
      moduleIds.push(id);
      moduleLoads.push(loadModule(target, resource));
      queuedModules.add(id);
    };
    if (ssrModules) {
      for (const id of ssrModules.keys()) {
        if (hasCompactId(state.installed, id)) continue;
        const resource = catalog.resources.get(id);
        if (!resource || resource.kind !== 'module') continue;
        queueModule(id, resource);
      }
    }
    for (let i = 0; i < closure.length; i++) {
      const id = closure[i];
      if (hasCompactId(state.installed, id) || queuedModules?.has(id)) continue;
      const resource = catalog.resources.get(id);
      if (resource?.kind === 'module') {
        queueModule(id, resource);
      }
    }
  }
  const ready = moduleLoads && moduleIds
    ? finishModuleLoads(target, onLazy ? undefined : rootId, moduleIds, moduleLoads, state)
    : undefined;
  if (onLazy) {
    const finish = (): Promise<void> | undefined => onLazy(rootId, target, catalog, closure, state, host!, linkElements);
    return ready ? ready.then(finish) : finish();
  }
  if (!ready) markClosureComplete(state, rootId);
  return ready;
}
