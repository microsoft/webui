// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared style-tree bookkeeping and ordered marker insertion used across
 * strategy-specific CSS runtimes without coupling Link, Style, and Module code.
 */

import {
  adoptPreparedSheets,
  COMPONENT_LAZY_OWNER,
  COMPONENT_ROOT_FRESH,
  listenLink,
} from './sheet-adopt.js';
import { resolveAsset } from '../asset-base.js';
import {
  catalogFor,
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
  /** First route-preinstalled Link added while adopted sheets existed. */
  p?: Element;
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

export function enableLinkCommon(): typeof appendStyleLink {
  createLinkSource = linkSource;
  return appendStyleLink;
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
      const pre = state.mo?.size || doc.adoptedStyleSheets?.length;
      installOrderedElements(doc, catalog, ids, state, directResourceMarkers(doc, state, catalog), (_t, _c, id, r, b, s) => {
        const el = r.kind === 'link' ? appendStyleLink(doc, id, r, b, s) : undefined;
        if (pre && el) state.p ??= el;
        return el;
      });
    },
  };
}

/** Append a preload `<link>` to `document.head` and settle on load, error, timeout, or throw. */
export function awaitPreloadLink<T>(
  link: HTMLLinkElement,
  finish: (reason?: string) => T,
): Promise<T> {
  return new Promise(resolve => {
    let timer: ReturnType<typeof setTimeout> | 0 = setTimeout(() => done('preload timeout'), 3_000);
    const done = (reason?: string): void => {
      if (!timer) return;
      clearTimeout(timer);
      timer = 0;
      link.onload = link.onerror = null;
      resolve(finish(reason));
    };
    link.onload = () => done();
    link.onerror = () => done('preload failed');
    try {
      document.head.appendChild(link);
    } catch (error) {
      done(error instanceof Error ? error.message : String(error));
    }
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
  let hrefs: Set<string> | undefined;
  for (const id of Object.keys(styles.resources)) {
    const resource = styles.resources[id];
    if (resource.kind === 'link' && !installed?.has(id)) (hrefs ??= new Set()).add(resource.href);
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
  catalog?: DocumentCatalog,
): void {
  const attr = 'data-webui-lazy-style';
  if (catalog) {
    if (node.hasAttribute('data-ws')) {
      scanSsrMarkerElements(node.querySelectorAll(`[${attr}]`), catalog, state, target);
    }
    return;
  }
  if (node.getAttribute(attr) === null) return;
  state.dl?.record(node, [node.getAttribute('data-webui-resource')!]);
  const scope = markerScope(target);
  if (node.parentNode !== scope) scope.appendChild(node);
  node.removeAttribute(attr);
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

export function createNonced<K extends 'style' | 'script'>(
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

export function dropCompactId(ids: CompactIds, id: string): CompactIds {
  if (ids === id) return undefined;
  if (typeof ids === 'object') ids.delete(id);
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
  state.i = addCompactId(state.i, id);
  const index = element && resource?.kind === 'link' ? state.dl?.byId : undefined;
  if (index) index.set(id, element as HTMLLinkElement);
  const members = resource?.members;
  if (!members) return;
  for (const m of members) {
    state.i = addCompactId(state.i, m);
    if (index) index.set(m, element as HTMLLinkElement);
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
    const resource = catalog.resources.get(id);
    if (
      !resource ||
      (strategy !== null && strategy !== resource.kind) ||
      candidate.localName !== (resource.kind === 'link' ? 'link' : 'style')
    ) {
      if (strategy !== 'module') catalog.n = 1;
      continue;
    }
    const kind = resource.kind;
    if (kind === 'style') {
      if (resource.css === null) resolveInlineStyle(catalog, id, candidate.textContent ?? '');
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
  if (existing !== undefined && typeof existing !== 'string') return existing;
  const state: TargetStyleState = {
    c: existing,
    i: existing,
  };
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
  const lateScan = (flags & COMPONENT_LAZY_OWNER) !== 0 && targetStates.has(target)
    && lazyComponentStylesRequested ? claimLazySsrNode : undefined;
  const state = targetStyleState(target, catalog, (flags & COMPONENT_ROOT_FRESH) !== 0);
  const route = source.parentElement;
  if (route?.localName === 'webui-route') {
    scanSsrMarkerElements(route.children, catalog, state, target);
  }
  lateScan?.(source, target, state, catalog);
  return state;
}

/** Anchor elements for the resources already present in a CSS tree. */
export function directResourceMarkers(
  target: StyleTarget,
  state: TargetStyleState,
  catalog: DocumentCatalog,
): Map<string, Element> | undefined {
  const scope = markerScope(target);
  const cached = state.m;
  const count = scope.childElementCount;
  if (cached && cached.c === count) return cached.m.size ? cached.m : undefined;
  if (!isDocument(target) && !count) return state.m = undefined;
  const candidates = scope.children;
  const markers = new Map<string, Element>();
  scanSsrMarkerElements(candidates, catalog, state, target, markers);
  state.m = { c: candidates.length, m: markers };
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
  const link = owner.createElement('link');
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
  target: StyleTarget,
  catalog: DocumentCatalog,
  id: string,
  resource: ComponentStyleResource,
  before: Element | null,
  staged: boolean,
) => Element | undefined;

export function demoteAdoptedSheets(
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  end: number,
  append: ResourceAppender,
  markers: Map<string, Element> | undefined,
  linkSheet?: (
    owner: Document,
    r: { href: string; base?: string },
    existingOnly?: boolean,
  ) => CSSStyleSheet | undefined,
  linkElements?: HTMLLinkElement[],
): Map<string, Element> | undefined {
  const root = target as ShadowRoot;
  const cur = root.adoptedStyleSheets;
  const mo = state.mo;
  if (end < 0 || (!cur?.length && !mo?.size)) return markers;
  const ids = new Set<string>(typeof state.i === 'string' ? [state.i] : state.i);
  mo?.forEach((_, id) => ids.add(id));
  const pending: Array<[string, ComponentStyleResource | undefined, CSSStyleSheet | undefined, number]> = [];
  for (const id of ids) {
    const r = catalog.resources.get(id);
    const inMo = mo?.has(id);
    const s = inMo ? mo!.get(id)
      : r?.kind === 'link' ? linkSheet?.(owningDocument(target), r, true)
      : (r as { sheet?: CSSStyleSheet } | undefined)?.sheet;
    const pos = s && cur ? cur.indexOf(s) : -1;
    if (inMo ? closure.indexOf(id) > end : pos < 0) continue;
    pending.push([id, r, s, pos]);
  }
  if (!pending.length) return markers;
  pending.sort((a, b) => (a[3] >>> 0) - (b[3] >>> 0));

  const scope = markerScope(target);
  markers ??= directResourceMarkers(target, state, catalog);
  const pre = state.p;
  state.p = undefined;
  let anc: Element | null = pre?.parentNode === scope ? pre : scope.firstElementChild;
  if (anc !== pre && markers) {
    for (const m of markers.values()) if (m.parentNode === scope) anc = m.nextElementSibling;
  }
  let next = cur;
  const me = state.me;

  for (let [id, r, s, pos] of pending) {
    mo?.delete(id);
    let el = me?.get(id);
    if (el) {
      me!.delete(id);
      markResourceInstalled(state, id, r, el);
    } else {
      const existing = markers?.get(id);
      if (existing?.localName === 'link') {
        (el = existing as HTMLLinkElement).disabled = false;
      } else {
        if (existing) { existing.remove(); markers!.delete(id); }
        if (r && (el = append(target, catalog, id, r, anc, false))) {
          markResourceInstalled(state, id, r, el);
        }
        state.m = undefined;
      }
      if (el?.localName === 'link' && !(el as HTMLLinkElement).sheet) {
        const link = el as HTMLLinkElement;
        linkElements?.push(link);
        if (pos >= 0) {
          pos = -1;
          const onSettle: EventListener = e => {
            listenLink(link, onSettle, true);
            if (e.type === 'load') {
              const sheets = root.adoptedStyleSheets;
              if (sheets?.includes(s!)) root.adoptedStyleSheets = sheets.filter(x => x !== s);
            }
          };
          listenLink(link, onSettle);
        }
      }
    }
    if (pos >= 0) next = next!.filter(x => x !== s);
    if (el) (markers ??= new Map()).set(id, el);
  }
  if (next !== cur) root.adoptedStyleSheets = next!;
  return markers;
}

export type ShadowPromoteLinkOps = readonly [
  tryAppendNative: (
    target: ShadowRoot,
    id: string,
    resource: { href: string; base?: string },
  ) => HTMLLinkElement | null | false,
  promotedSheet: (
    owner: Document,
    resource: { href: string; base?: string },
    existingOnly?: boolean,
  ) => CSSStyleSheet | undefined,
  install: (
    host: HTMLElement,
    target: ShadowRoot,
    links: readonly HTMLLinkElement[],
    flags: number,
    startedAt?: number,
  ) => void,
  ...unknown[],
];
export type ShadowPromoteStyleOps = readonly [
  append: (
    target: StyleTarget,
    catalog: DocumentCatalog,
    id: string,
    resource: Extract<ComponentStyleResource, { kind: 'style' }>,
    before?: Element | null,
  ) => Element,
  promote: (
    catalog: DocumentCatalog,
    id: string,
    resource: Extract<ComponentStyleResource, { kind: 'style' }>,
    owner: Document,
    flags: number,
  ) => CSSStyleSheet | undefined,
  ...unknown[],
];

/**
 * Adopt shared sheets for every Link or inline Style resource a ShadowRoot
 * closure still needs.
 */
export function adoptPromotedClosure(
  target: ShadowRoot,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  flags: number,
  opShadow?: ShadowPromoteLinkOps,
  opStyle?: ShadowPromoteStyleOps,
): boolean {
  const owner = target.ownerDocument;
  let ids: string[] | undefined;
  let sheets: CSSStyleSheet[] | undefined;
  let covered: Set<string> | undefined;
  for (const id of closure) {
    if (hasCompactId(state.i, id) || covered?.has(id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind === 'module') continue;
    const sheet = resource.kind === 'link'
      ? opShadow?.[1](owner, resource)
      : opStyle?.[1](catalog, id, resource, owner, flags);
    if (!sheet) return false;
    (sheets ??= []).push(sheet);
    (ids ??= []).push(id);
    const members = resource.members;
    if (!members) continue;
    covered ??= new Set();
    for (const m of members) covered.add(m);
  }
  if (!ids || !adoptPreparedSheets(target, sheets!, flags)) return false;
  for (const id of ids) {
    markResourceInstalled(state, id, catalog.resources.get(id));
  }
  return true;
}

/** Install the only resource in a fresh ShadowRoot, avoiding a record when possible. */
export function tryInstallFreshStyle(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement,
  flags: number,
  catalog: DocumentCatalog,
  closure: readonly string[] | undefined,
  opShadow?: ShadowPromoteLinkOps,
  opStyle?: ShadowPromoteStyleOps,
): boolean {
  if (
    (flags & COMPONENT_ROOT_FRESH) === 0 ||
    closure?.length !== 1 ||
    isDocument(target) ||
    target.firstChild !== null ||
    host.parentElement?.localName === 'webui-route' ||
    targetStates.has(target)
  ) {
    return false;
  }
  const id = closure[0];
  const resource = catalog.resources.get(id);
  if (!resource) return false;
  let unsettledLink: HTMLLinkElement | undefined;
  if (opStyle && resource.kind === 'style') {
    const sheet = opStyle[1](catalog, id, resource, target.ownerDocument, flags);
    if (!sheet || !adoptPreparedSheets(target, [sheet], flags)) {
      opStyle[0](target, catalog, id, resource);
    }
  } else if (opShadow && resource.kind === 'link' && !resource.members) {
    const link = opShadow[0](target, id, resource);
    if (link === false) return false;
    if (link) unsettledLink = link;
  } else {
    return false;
  }
  if (rootId === id && !resource.members && !unsettledLink) {
    targetStates.set(target, rootId);
  } else {
    const state: TargetStyleState = {};
    markResourceInstalled(state, id, resource);
    targetStates.set(target, state);
    if (unsettledLink) opShadow?.[2](host, target, [unsettledLink], flags);
    markClosureComplete(state, rootId);
  }
  return true;
}

export type ShadowPromoteOps = readonly [
  typeof adoptPromotedClosure,
  typeof tryInstallFreshStyle,
];

export const shadowPromoteOps: ShadowPromoteOps = [
  adoptPromotedClosure,
  tryInstallFreshStyle,
];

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
      const element = append(target, catalog, id, resource, anchor ?? null, !linkElements);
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
