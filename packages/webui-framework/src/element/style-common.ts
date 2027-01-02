// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared style-tree bookkeeping and ordered marker insertion used across
 * strategy-specific CSS runtimes without coupling Link, Style, and Module code.
 */

import {
  COMPONENT_LAZY_OWNER,
  COMPONENT_ROOT_FRESH,
  listenLink,
} from './sheet-adopt.js';
import { resolveAsset } from '../asset-base.js';
import {
  catalogFor,
  existingCatalogFor,
  resolveInlineStyle,
  type ComponentStyles,
  type ComponentStyleResource,
  type DocumentCatalog,
} from './style-catalog.js';
import { lazyComponentStylesRequested, requestLazyComponentStyles } from './style-runtime.js';

declare const __WEBUI_DEV__: boolean;

/** One ID, or a Set once a second distinct ID is added. */
export type CompactIds = string | Set<string> | undefined;

/**
 * Style bookkeeping for one Document or ShadowRoot.
 *
 * The expanded record is used for targets that do more than install a single
 * resource under its own ID. Its ID collections remain strings until a second
 * distinct ID is added.
 */
export interface TargetStyleState {
  /** Closure root IDs fully installed in this tree. */
  c?: CompactIds;
  /** Resource IDs installed in this tree, including bundle members. */
  i?: CompactIds;
  /** Cached direct resource markers; see {@link directResourceMarkers}. */
  m?: ResourceMarkerCache;
  /** SSR Module markers by resource ID, in document order. */
  me?: Map<string, Element>;
  mo?: ModuleAdoptionState;
  dl?: DocumentLinks;
}

/** Renderer-owned native links. Only routed Link documents allocate this index. */
export interface DocumentLinks {
  catalog: DocumentCatalog;
  byId: Map<string, HTMLLinkElement>;
  uses: WeakMap<Node, Set<string>>;
  install(ids: readonly string[]): void;
  record(host: Element | undefined, ids: readonly string[], owner?: Node): void;
}

/**
 * Cached anchor elements for one CSS tree's direct resource markers.
 */
export interface ResourceMarkerCache {
  c: number;
  m: Map<string, Element>;
}

/**
 * Module adoption bookkeeping for one CSS tree.
 * Insertion order is the closure request order.
 */
export type ModuleAdoptionState = Map<string, CSSStyleSheet | undefined>;

export type StyleTarget = Document | ShadowRoot;

export interface WebUIStyleGlobal {
  nonce?: string;
  styles?: string[];
  [key: string]: unknown;
}

// A string represents one resource installed by a closure with the same ID.
export const targetStates = new WeakMap<StyleTarget, TargetStyleState | string>();

let createLinkSource: typeof linkSource | undefined;

function appendStyleLink(
  target: StyleTarget,
  id: string,
  resource: { href: string; base?: string },
  before: Element | null,
  staged: boolean,
): HTMLLinkElement {
  const doc = owningDocument(target);
  return appendLinkResource(doc, markerScope(target), id, resolveAsset(resource.href, doc, resource), before, staged);
}

export const linkStyleWaits = new WeakMap<Element, Promise<unknown>>();

function awaitClosureLinks(
  closure: readonly string[],
  target: StyleTarget,
  state: TargetStyleState,
  catalog: DocumentCatalog,
  inserted: readonly HTMLLinkElement[] | undefined,
  lazy?: boolean,
  markers: Map<string, Element> | undefined = directResourceMarkers(target, state, catalog),
): Promise<void> | undefined {
  let waits: Promise<unknown>[] | undefined;
  for (const id of closure) {
    const link = (markers?.get(id) ?? state.dl?.byId.get(id)) as HTMLLinkElement | undefined;
    if (!link?.rel || link.disabled || link.sheet) continue;
    let p = linkStyleWaits.get(link);
    const own = !!inserted?.includes(link);
    if (!p && (own || lazy)) {
      p = new Promise<void>((resolve, reject) => {
        const settled: EventListener = event => {
          listenLink(link, settled, true);
          linkStyleWaits.delete(link);
          if (event.type === 'load') return resolve();
          evictLinkResource(link, state, catalog);
          reject(new Error((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? '[WebUI] Stylesheet failed to load: ' : '') + link.href));
        };
        listenLink(link, settled);
      });
      if (own) linkStyleWaits.set(link, p);
    }
    if (p) (waits ??= []).push(p);
  }
  return waits && Promise.all(waits).then(() => {});
}

export type LinkCommonOps = readonly [
  append: typeof appendStyleLink,
  awaitLinks: typeof awaitClosureLinks,
  cancelWait: (host: HTMLElement) => void,
];

export function enableLinkCommon(): LinkCommonOps {
  createLinkSource = linkSource;
  return [appendStyleLink, awaitClosureLinks, host => { linkStyleWaits.delete(host); }];
}

function linkSource(doc: Document, state: TargetStyleState, catalog: DocumentCatalog): DocumentLinks {
  const uses = new WeakMap<Node, Set<string>>();
  return {
    catalog, byId: new Map(), uses,
    record(host, ids, owner) {
      if (!host || !ids.length) return;
      owner ??= host.closest('webui-route') ?? doc;
      const current = uses.get(owner);
      if (current) for (const id of ids) current.add(id);
      else uses.set(owner, new Set(ids));
    },
    install(ids) {
      installOrderedElements(doc, catalog, ids, state, directResourceMarkers(doc, state, catalog), (id, r, b, s) =>
        r.kind === 'link' ? appendStyleLink(doc, id, r, b, s) : undefined,
      );
    },
  };
}

/** Append a preload `<link>` to `document.head` and settle on load, error, timeout, or throw. */
export function awaitPreloadLink<T>(
  link: HTMLLinkElement,
  finish: (reason?: string) => T,
): Promise<T> {
  return new Promise(resolve => {
    const done = (reason?: string): void => {
      if (!timer) return;
      clearTimeout(timer);
      timer = 0;
      link.onload = link.onerror = null;
      resolve(finish(reason));
    };
    let timer: ReturnType<typeof setTimeout> | 0 = setTimeout(done, 3_000, 'preload timeout');
    link.onload = () => done();
    link.onerror = () => done('preload failed');
    try { document.head.appendChild(link); } catch (e) { done((e as Error)?.message ?? String(e)); }
  });
}

/** Collect deduplicated Link hrefs for a list of style closure roots. */
export function collectRootLinkHrefs(
  roots: readonly string[],
  owner: Document = document,
): string[] | undefined {
  const { closures, resources } = catalogFor(owner);
  let hrefs: Set<string> | undefined;
  for (const root of roots) {
    const closure = closures.get(root);
    if (closure) {
      for (const id of closure) {
        const resource = resources.get(id);
        if (resource?.kind === 'link') (hrefs ??= new Set()).add(resource.href);
      }
    }
  }
  return hrefs && [...hrefs];
}

/** Collect deduplicated Link hrefs for non-resident entries in a registered catalog. */
export function collectStyleLinkHrefs(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): string[] | undefined {
  const installed = resident?.();
  const cat = typeof document < 'u' && existingCatalogFor(document);
  const seen = cat ? targetStyleState(document, cat).i : undefined;
  let hrefs: Set<string> | undefined;
  for (const id of Object.keys(styles.resources)) {
    const r = styles.resources[id];
    if (r.kind === 'link' && !installed?.has(id) && !hasCompactId(seen, id)) (hrefs ??= new Set()).add(r.href);
  }
  return hrefs && [...hrefs];
}
export function documentLinks(doc: Document, refresh = false): DocumentLinks {
  const catalog = catalogFor(doc);
  const state = targetStyleState(doc, catalog);
  if (!state.dl || refresh) {
    const scope = state.dl ? doc.head : doc;
    state.dl ??= linkSource(doc, state, catalog);
    scanSsrMarkerElements(scope.querySelectorAll('link[data-webui-resource]'), catalog, state, doc);
  }
  return state.dl;
}

/** Enable lazy SSR style claiming before the lazy entry starts hydration. */
export function enableLazyComponentStyles(): void {
  requestLazyComponentStyles();
}

function claimLazySsrNode(
  node: Element,
  target: StyleTarget,
  state: TargetStyleState,
): void {
  if (node.getAttribute('data-webui-lazy-style') === null) return;
  state.dl?.record(node, [node.getAttribute('data-webui-resource')!]);
  const scope = markerScope(target);
  if (node.parentNode !== scope) scope.appendChild(node);
  node.removeAttribute('data-webui-lazy-style');
  state.m = undefined;
}

export function isDocument(target: StyleTarget): target is Document {
  return target.nodeType === 9;
}

export function owningDocument(target: StyleTarget): Document {
  return isDocument(target) ? target : target.ownerDocument;
}

export function styleGlobal(owner: Document): WebUIStyleGlobal | undefined {
  return owner.defaultView?.__webui ??
    (owner === globalThis.document ? globalThis.window?.__webui : undefined);
}

/** Read the owning document's configured CSP nonce for dynamic resources. */
export function readNonce(owner: Document): string {
  return styleGlobal(owner)?.nonce ||
    owner.querySelector?.<HTMLMetaElement>('meta[name="webui-nonce"]')?.content ||
    '';
}

export function createNonced<K extends 'style' | 'script' | 'link'>(
  owner: Document,
  tag: K,
): HTMLElementTagNameMap[K] {
  const el = owner.createElement(tag);
  const nonce = readNonce(owner);
  if (nonce) el.nonce = nonce;
  return el;
}

export function hasCompactId(ids: CompactIds, id: string): boolean {
  return ids === id || (typeof ids === 'object' && ids.has(id));
}

export function addCompactId(ids: CompactIds, id: string): string | Set<string> {
  if (ids === undefined || ids === id) return id;
  if (typeof ids === 'string') return new Set([ids, id]);
  ids.add(id);
  return ids;
}

export function markClosureComplete(state: TargetStyleState, rootId: string): void {
  state.c = addCompactId(state.c, rootId);
}

export function markerScope(target: StyleTarget): Element | ShadowRoot {
  return isDocument(target) ? target.head : target;
}

export function markResourceInstalled(
  state: TargetStyleState,
  id: string,
  resource: ComponentStyleResource | undefined,
  element?: Element,
): void {
  const index = element && resource?.kind === 'link' ? state.dl?.byId : undefined;
  const members = resource?.members;
  for (let i = -1; i < (members?.length ?? 0); i++) {
    const k = i < 0 ? id : members![i];
    state.i = addCompactId(state.i, k);
    if (index) index.set(k, element as HTMLLinkElement);
  }
}

export function evictLinkResource(
  link: HTMLLinkElement,
  state: TargetStyleState,
  catalog: DocumentCatalog,
): void {
  link.remove();
  state.m = state.c = undefined;
  const id = link.getAttribute('data-webui-resource')!;
  const byId = state.dl?.byId;
  const members = catalog.resources.get(id)?.members;
  for (let i = -1; i < (members?.length ?? 0); i++) {
    const k = i < 0 ? id : members![i];
    if (byId?.get(k) === link) byId.delete(k);
    if (state.i === k) state.i = undefined;
    else if (typeof state.i === 'object') state.i.delete(k);
  }
}

export function scanSsrMarkerElements(
  candidates: ArrayLike<Element>,
  catalog: DocumentCatalog,
  state: TargetStyleState,
  target: StyleTarget,
  direct?: Map<string, Element>,
): void {
  for (let i = 0; i < candidates.length; i++) {
    const candidate = candidates[i];
    const id = candidate.getAttribute('data-webui-resource');
    if (id === null) continue;
    const strategy = candidate.getAttribute('data-webui-strategy');
    const resource = catalog.resources.get(id), kind = resource?.kind;
    if (!kind || (strategy !== null && strategy !== kind) || candidate.localName !== (kind === 'link' ? 'link' : 'style')) {
      if (strategy !== 'module') catalog.k |= 1;
      continue;
    }
    if (kind === 'style') {
      if (resource!.css === null) resolveInlineStyle(catalog, id, candidate.textContent ?? '');
      candidate.removeAttribute('data-ws-style');
    }
    if (kind !== 'module') markResourceInstalled(state, id, resource, candidate);
    if (direct) {
      if (!direct.has(id)) direct.set(id, candidate);
    } else {
      if (lazyComponentStylesRequested) {
        claimLazySsrNode(candidate, target, state);
        if (candidates[i] !== candidate) i--;
      }
      if (kind === 'module') {
        const modules = state.me ??= new Map();
        if (!modules.has(id)) modules.set(id, candidate);
      }
    }
  }
}

/** Return a target's bookkeeping, claiming its SSR markers on first use. */
export function targetStyleState(
  target: StyleTarget,
  catalog: DocumentCatalog,
  freshShadow = false,
): TargetStyleState {
  const existing = targetStates.get(target);
  if (typeof existing === 'object') return existing;
  const state: TargetStyleState = { c: existing, i: existing };
  targetStates.set(target, state);
  if (isDocument(target) && styleGlobal(target)?.documentLinkRoot && createLinkSource) {
    state.dl = createLinkSource(target, state, catalog);
  }
  if (existing === undefined && !(freshShadow && !isDocument(target) && target.firstChild === null)) {
    scanSsrMarkerElements(
      target.querySelectorAll('link[data-webui-resource],style[data-webui-resource]'),
      catalog, state, target,
    );
  }
  return state;
}

/** Claim compiler-emitted SSR styles before installing a component closure. */
export function claimSsrComponentStyles(
  source: Element,
  target: StyleTarget,
  catalog: DocumentCatalog,
  flags: number,
): TargetStyleState {
  const late = (flags & COMPONENT_LAZY_OWNER) !== 0 && targetStates.has(target)
    && lazyComponentStylesRequested && source.hasAttribute('data-ws');
  const state = targetStyleState(target, catalog, (flags & COMPONENT_ROOT_FRESH) !== 0);
  const route = source.parentElement;
  if (route?.localName === 'webui-route') {
    scanSsrMarkerElements(route.children, catalog, state, target);
  }
  if (late) scanSsrMarkerElements(source.querySelectorAll('[data-webui-lazy-style]'), catalog, state, target);
  return state;
}

/** Anchor elements for the resources already present in a CSS tree. */
export function directResourceMarkers(
  target: StyleTarget,
  state: TargetStyleState,
  catalog: DocumentCatalog,
): Map<string, Element> | undefined {
  const scope = markerScope(target), cached = state.m, count = scope.childElementCount;
  if (cached && cached.c === count) return cached.m.size ? cached.m : undefined;
  if (!isDocument(target) && !count) return state.m = undefined;
  const markers = new Map<string, Element>();
  scanSsrMarkerElements(scope.children, catalog, state, target, markers);
  state.m = { c: scope.childElementCount, m: markers };
  return markers.size ? markers : undefined;
}

export function insertMarker<T extends Element>(
  parent: ParentNode,
  node: T,
  id: string,
  kind: string,
  before: Element | null,
): T {
  node.setAttribute('data-webui-resource', id);
  node.setAttribute('data-webui-strategy', kind);
  parent.insertBefore(node, before);
  return node;
}

export function appendLinkResource(
  owner: Document,
  parent: ParentNode,
  id: string,
  href: string,
  before: Element | null,
  staged = false,
): HTMLLinkElement {
  const link = createNonced(owner, 'link');
  link.rel = 'stylesheet';
  link.href = href;
  if (staged) link.media = 'not all';
  return insertMarker(parent, link, id, 'link', before);
}

/** Warn when a closure asks for an order the tree has already contradicted. */
export function warnOnContradictoryOrder(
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

export type ResourceAppender = (
  id: string,
  resource: ComponentStyleResource,
  before: Element | null,
  staged: boolean,
) => Element | undefined;

export function installOrderedElements(
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  markers: Map<string, Element> | undefined,
  append: ResourceAppender,
  rootId?: string,
  linkElements?: HTMLLinkElement[],
): void {
  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && markers) {
    warnOnContradictoryOrder(rootId ?? 'route', closure, markers);
  }
  const scope = markerScope(target);
  const count = closure.length;
  const cached = state.m;
  let start = 0;
  for (let end = markers ? 0 : count; end <= count; end++) {
    let anchor: Element | undefined;
    if (markers && end < count) {
      const id = closure[end];
      anchor = markers.get(id) ?? state.dl?.byId.get(id);
      if (anchor?.parentNode !== scope) continue;
    }
    for (; start < end; start++) {
      const id = closure[start];
      if (hasCompactId(state.i, id)) continue;
      const resource = catalog.resources.get(id);
      if (!resource) continue;
      const element = append(id, resource, anchor ?? null, !linkElements);
      if (!element) continue;
      if (cached) {
        cached.c++;
        cached.m.set(id, element);
      }
      if (resource.kind === 'link') linkElements?.push(element as HTMLLinkElement);
      markResourceInstalled(state, id, resource, element);
    }
    start = end + 1;
  }
}
