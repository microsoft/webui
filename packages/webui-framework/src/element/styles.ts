// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  adoptPreparedSheets,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  installComponentLinkStyles,
  isNativeOnlyComponentLink,
  isSettledNativeComponentLink,
  performanceNow,
  listenLink,
  promotedComponentLinkSheet,
  supportsConstructableStylesheets,
} from './link-styles.js';
import { setImportMapContent } from '../trusted-types-policy.js';
import { resolveAsset } from '../asset-base.js';
import {
  catalogFor,
  existingCatalogFor,
  fail,
  registerComponentStyleCatalog,
  resolveInlineStyle,
  setInlineStyleHarvester,
} from './style-catalog.js';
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
    state.documentLinks?.record(node, [node.getAttribute('data-webui-resource')!]);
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
  completed?: CompactIds;
  /** Resource IDs installed in this tree, including bundle members. */
  installed?: CompactIds;
  /** Cached direct resource markers; see {@link directResourceMarkers}. */
  markers?: ResourceMarkerCache;
  /** SSR Module markers by resource ID, in document order. */
  moduleElements?: Map<string, Element>;
  moduleOrder?: ModuleAdoptionState;
  documentLinks?: DocumentLinks;
}

/** Renderer-owned native links. Only routed Link documents allocate this index. */
interface DocumentLinks {
  catalog: DocumentCatalog;
  byId: Map<string, HTMLLinkElement>;
  uses: WeakMap<Node, Set<string>>;
  install(ids: readonly string[]): void;
  record(host: Element | undefined, ids: readonly string[], owner?: Node): void;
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
// An undefined slot is a registered import-map specifier with no current load.
const moduleLoadsByDocument = new WeakMap<Document, Map<string, Promise<CSSStyleSheet> | undefined>>();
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
  return owner.defaultView?.__webui ??
    (owner === globalThis.document ? globalThis.window?.__webui : undefined);
}

/** Read the owning document's configured CSP nonce for dynamic resources. */
function readNonce(owner: Document): string {
  return styleGlobal(owner)?.nonce ||
    owner.querySelector<HTMLMetaElement>('meta[name="webui-nonce"]')?.content ||
    '';
}

function hasCompactId(ids: CompactIds, id: string): boolean {
  return typeof ids === 'string' ? ids === id : ids?.has(id) === true;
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
  };
  targetStates.set(target, state);
  if (isDocument(target) && styleGlobal(target)?.documentLinkRoot) {
    state.documentLinks = linkSource(target, state, catalog);
  }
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
  resource: ComponentStyleResource | undefined,
  element?: Element,
): void {
  state.installed = addCompactId(state.installed, id);
  const index = element && resource?.kind === 'link' ? state.documentLinks?.byId : undefined;
  if (index) index.set(id, element as HTMLLinkElement);
  const members = resource?.members;
  if (!members) return;
  for (let i = 0; i < members.length; i++) {
    state.installed = addCompactId(state.installed, members[i]);
    if (index) index.set(members[i], element as HTMLLinkElement);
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
  direct?: Map<string, Element>,
): void {
  for (let i = 0; i < candidates.length; i++) {
    const candidate = candidates[i];
    const id = candidate.getAttribute('data-webui-resource');
    if (id === null) continue;
    const resource = catalog.resources.get(id);
    if (!resource || !isMatchingResourceMarker(candidate, resource)) continue;
    if (resource.kind === 'style') {
      if (resource.css === null) resolveInlineStyle(catalog, id, candidate.textContent ?? '');
      candidate.removeAttribute('data-ws-style');
    }
    if (resource.kind !== 'module') markResourceInstalled(state, id, resource, candidate);
    if (direct) {
      if (!direct.has(id)) direct.set(id, candidate);
    } else if (lazySsrHook) {
      lazySsrHook(candidate, target, state);
      // Moving a direct child out of a live HTMLCollection shifts remaining indices.
      if (candidates[i] !== candidate) i--;
    }
    if (!direct && resource.kind === 'module') {
      const modules = state.moduleElements ??= new Map();
      if (!modules.has(id)) modules.set(id, candidate);
    }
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
 * {@link installElements}, because otherwise every closure install re-reads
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
  scanSsrMarkerElements(candidates, catalog, state, target, markers);
  state.markers = { count: candidates.length, markers };
  return markers.size > 0 ? markers : undefined;
}

function insertMarker<T extends Element>(parent: ParentNode, node: T, id: string, kind: string, before: Element | null): T {
  node.setAttribute('data-webui-resource', id);
  node.setAttribute('data-webui-strategy', kind);
  parent.insertBefore(node, before);
  return node;
}

function appendLinkResource(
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

/**
 * Scan element subtrees for SSR `<style data-webui-resource>` elements and
 * populate pending `css: null` catalog entries. Roots are popped in LIFO
 * order, so `[body, head]` scans `<head>` first and stops early when `target`
 * resolves without traversing `<body>`.
 */
export function harvestInlineStyles(
  roots: Document | ArrayLike<Node | null>,
  catalog: DocumentCatalog,
  target?: { css: string | null },
): void {
  if (!catalog.pendingInline) return;
  const list = isDocument(roots as StyleTarget)
    ? [(roots as Document).body, (roots as Document).head]
    : roots as ArrayLike<Node | null>;
  const stack: ParentNode[] = [];
  for (let i = 0; i < list.length; i++) {
    const r = list[i];
    if (r?.nodeType === 1) stack.push(r as Element);
  }
  for (
    let node: ParentNode | undefined;
    catalog.pendingInline && (!target || target.css === null) && (node = stack.pop());
  ) {
    const el = node as Element;
    if (el.localName === 'style') {
      const id = el.getAttribute('data-webui-resource');
      if (id !== null && el.getAttribute('data-webui-strategy') === 'style') {
        resolveInlineStyle(catalog, id, el.textContent ?? '');
      }
    } else {
      for (let c = node.firstElementChild; c; c = c.nextElementSibling) stack.push(c);
      if (el.shadowRoot) stack.push(el.shadowRoot);
    }
  }
}

/**
 * Capture any unresolved inline SSR `<style>` sources inside a subtree before
 * conditional/repeat, route, or reconnect teardown removes it from the document.
 */
export function captureInlineStylesBeforeRemove(nodes: ArrayLike<Node>): void {
  const first = nodes[0];
  if (!first || first.isConnected === false) return;
  const catalog = existingCatalogFor(owningDocument(first as StyleTarget));
  if (catalog) harvestInlineStyles(nodes, catalog);
}

/** Validate and publish definitions and ordered closures for one owning Document. */
export function registerComponentStyles(value: unknown, document?: Document): void {
  setInlineStyleHarvester(harvestInlineStyles);
  registerComponentStyleCatalog(value, document);
}

function resolveStyleCss(
  catalog: DocumentCatalog,
  id: string,
  resource: Extract<ComponentStyleResource, { kind: 'style' }>,
  owner: Document,
): string {
  if (resource.css === null) {
    harvestInlineStyles(owner, catalog, resource);
    if (resource.pending !== undefined) resolveInlineStyle(catalog, id, resource.pending);
  }
  return resource.css ?? fail(`Missing component style resource "${id}".`);
}

function createNonced<K extends 'style' | 'script'>(
  owner: Document,
  tag: K,
): HTMLElementTagNameMap[K] {
  const el = owner.createElement(tag);
  const nonce = readNonce(owner);
  if (nonce) el.nonce = nonce;
  return el;
}

/** Promote an inline style resource once into a per-Document shared CSSStyleSheet. */
function promoteInlineStyle(
  catalog: DocumentCatalog,
  id: string,
  resource: Extract<ComponentStyleResource, { kind: 'style' }>,
  owner: Document,
  flags: number,
): CSSStyleSheet | undefined {
  if (flags & (COMPONENT_LINKS_EAGER | COMPONENT_LAZY_OWNER)) return;
  if (resource.sheet !== undefined) return resource.sheet || undefined;
  if (!supportsConstructableStylesheets()) return;
  const css = resolveStyleCss(catalog, id, resource, owner);
  if (!/@(?:import\b|[a-z]*\\)/i.test(css)) {
    try {
      const sheet = new ((owner.defaultView as typeof globalThis | null)?.CSSStyleSheet ?? CSSStyleSheet)();
      sheet.replaceSync(css);
      return (resource.sheet = sheet);
    } catch {
      // Fall through to mark unpromotable and keep the <style> fallback.
    }
  }
  resource.sheet = false;
}

function appendResource(
  target: StyleTarget,
  catalog: DocumentCatalog,
  id: string,
  resource: Exclude<ComponentStyleResource, { kind: 'module' }>,
  before: Element | null = null,
  staged = false,
): Element {
  const document = owningDocument(target);
  const parent = markerScope(target);
  if (resource.kind === 'link') {
    return appendLinkResource(document, parent, id, resolveAsset(resource.href, document, resource), before, staged);
  }
  const style = createNonced(document, 'style');
  style.textContent = resolveStyleCss(catalog, id, resource, document);
  return insertMarker(parent, style, id, 'style', before);
}

/** Install the import map for a specifier not already seeded by SSR. */
function installModuleImportMap(
  owner: Document,
  specifier: string,
  css: string,
): void {
  const script = createNonced(owner, 'script');
  script.type = 'importmap';
  setImportMapContent(script, specifier, css, owner.defaultView);
  owner.head.appendChild(script);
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
    for (const name of styleGlobal(owner)?.styles ?? []) loads.set(name, undefined);
    moduleLoadsByDocument.set(owner, loads);
  }
  const existing = loads.get(specifier);
  if (existing) return existing;

  if (!loads.has(specifier)) {
    installModuleImportMap(owner, specifier, css);
    loads.set(specifier, undefined);
  }

  const promise = loadCssModule(specifier)
    .then((module: CssModule) => module.default);
  loads.set(specifier, promise);
  void promise.catch(() => {
    if (loads.get(specifier) === promise) loads.set(specifier, undefined);
  });
  return promise;
}

function markClosureComplete(state: TargetStyleState, rootId: string): void {
  state.completed = addCompactId(state.completed, rootId);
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
  rootId?: string,
  // Mounts collect inserted links; route preparation stages only native links, non-applying.
  linkElements?: HTMLLinkElement[],
): void {
  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && markers) {
    warnOnContradictoryOrder(rootId ?? 'route', closure, markers);
  }
  // Insert each missing run before its next direct anchor, in source order.
  const scope = markerScope(target);
  const count = closure.length;
  const cached = state.markers;
  let start = 0;
  for (let end = markers ? 0 : count; end <= count; end++) {
    let anchor: Element | undefined;
    if (markers && end < count) {
      const id = closure[end];
      anchor = markers.get(id) ?? state.documentLinks?.byId.get(id);
      if (anchor?.parentNode !== scope) continue;
    }
    for (; start < end; start++) {
      const id = closure[start];
      if (hasCompactId(state.installed, id)) continue;
      const resource = catalog.resources.get(id);
      if (!resource || resource.kind === 'module' || (!linkElements && resource.kind !== 'link')) continue;
      const element = appendResource(target, catalog, id, resource, anchor, !linkElements);
      if (cached) {
        cached.count++;
        cached.markers.set(id, element);
      }
      if (resource.kind === 'link') linkElements?.push(element as HTMLLinkElement);
      markResourceInstalled(state, id, resource, element);
    }
    start = end + 1;
  }
}

/** Open the normal document installer for a routed Link build. */
export function documentLinks(doc: Document, refresh = false): DocumentLinks {
  const catalog = catalogFor(doc);
  const state = targetStyleState(doc, catalog);
  if (!state.documentLinks || refresh) {
    // A native marker may predate its catalog definition, even at the same head child count.
    const scope = state.documentLinks ? doc.head : doc;
    state.documentLinks ??= linkSource(doc, state, catalog);
    scanSsrMarkerElements(scope.querySelectorAll('link[data-webui-resource]'), catalog, state, doc);
  }
  return state.documentLinks;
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
      installElements(doc, catalog, ids, state, directResourceMarkers(doc, state, catalog));
    },
  };
}

/**
 * Adopt shared sheets for every Link or inline Style resource a ShadowRoot
 * closure still needs.
 *
 * For Link resources, applies only when earlier roots mounted all of them and
 * each shared sheet exists or can be promoted from a loaded link. For Style
 * resources, promotes each resource once per Document via `CSSStyleSheet` and
 * adopts the shared sheets in closure order. Any unpromotable resource falls
 * back cleanly to the native element install path.
 */
function adoptPromotedClosure(
  target: ShadowRoot,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  flags: number,
): boolean {
  const owner = target.ownerDocument;
  let ids: string[] | undefined;
  let sheets: CSSStyleSheet[] | undefined;
  let covered: Set<string> | undefined;
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
    if (hasCompactId(state.installed, id) || covered?.has(id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource || resource.kind === 'module') continue;
    const sheet = resource.kind === 'link'
      ? promotedComponentLinkSheet(owner, resolveAsset(resource.href, owner, resource))
      : promoteInlineStyle(catalog, id, resource, owner, flags);
    if (!sheet) return false;
    (sheets ??= []).push(sheet);
    (ids ??= []).push(id);
    // Mirror element installation: a bundle's members count as installed for
    // the rest of this closure.
    const members = resource.members;
    if (!members) continue;
    covered ??= new Set();
    for (let m = 0; m < members.length; m++) covered.add(members[m]);
  }
  if (!ids || !adoptPreparedSheets(target, sheets!, flags)) return false;
  for (let i = 0; i < ids.length; i++) {
    markResourceInstalled(state, ids[i], catalog.resources.get(ids[i]));
  }
  return true;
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
  const state = styleState.moduleOrder!;
  const catalog = catalogFor(owningDocument(target));
  for (let i = 0; i < sheets.length; i++) {
    state.set(ids[i], sheets[i]);
  }
  applyModuleOrder(target, state);
  const markers = styleState.moduleElements;
  for (let i = 0; i < sheets.length; i++) {
    const id = ids[i];
    markResourceInstalled(styleState, id, catalog.resources.get(id));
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
  } finally {
    if (sheets.length > 0) {
      commitModules(target, ids, sheets, styleState);
    }
  }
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
        const index = state.documentLinks?.byId;
        if (index) {
          for (const [key, element] of index) if (element === link) index.delete(key);
        }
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
    if (!isDocument(target) && linkElements?.length) {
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
  catalog: DocumentCatalog,
): boolean {
  let unsettledLink: HTMLLinkElement | undefined;
  if (resource.kind === 'style') {
    const sheet = promoteInlineStyle(catalog, id, resource, target.ownerDocument, flags);
    if (!sheet || !adoptPreparedSheets(target, [sheet], flags)) {
      appendResource(target, catalog, id, resource);
    }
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
    const state: TargetStyleState = {};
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
  if (mounting && host && (flags & COMPONENT_ROOT_FRESH) !== 0 &&
      closure?.length === 1 && !isDocument(target) &&
      target.firstChild === null && host.parentElement?.localName !== 'webui-route' &&
      !targetStates.has(target)) {
    const id = closure[0];
    const resource = catalog.resources.get(id);
    if (resource && tryInstallFreshStyle(rootId, id, target, host, resource, flags, catalog)) {
      return undefined;
    }
  }
  const claimed = mounting && host && catalog.resources.size !== 0
    ? claimSsrComponentStyles(host, target, catalog, flags)
    : undefined;
  // An empty own closure can still need SSR Module resources from its CSS tree.
  if (!closure || (mounting && closure.length === 0 && catalog.resources.size === 0)) return undefined;
  const state = claimed ?? targetStyleState(target, catalog);
  if (hasCompactId(state.completed, rootId)) {
    state.documentLinks?.record(host, closure);
    return undefined;
  }

  let hasElementWork = false;
  let modules: Set<string> | undefined;
  if (state.moduleElements) {
    for (const id of state.moduleElements.keys()) {
      if (!hasCompactId(state.installed, id)) (modules ??= new Set()).add(id);
    }
  }
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
    if (hasCompactId(state.installed, id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource) fail(`Missing component style resource "${id}" for closure "${rootId}".`);
    if (resource.kind === 'module') {
      (modules ??= new Set()).add(id);
    } else {
      hasElementWork = true;
    }
  }

  let linkElements: HTMLLinkElement[] | undefined;
  if (hasElementWork) {
    const markers = onLazy
      ? undefined
      : directResourceMarkers(target, state, catalog);
    const isShadowMount = !onLazy && host !== undefined && !isDocument(target);
    // Existing markers anchor native insertion order, so only an unmarked
    // root may replace its links with shared sheets.
    const adopted =
      isShadowMount &&
      markers === undefined &&
      adoptPromotedClosure(target, catalog, closure, state, flags);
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
      );
      if (isShadowMount) {
        installComponentLinkStyles(host, target, linkElements, flags, linkStartedAt);
      }
    }
  }

  state.documentLinks?.record(host, closure);

  let ready: Promise<void> | undefined;
  if (modules) {
    const order = state.moduleOrder ??= new Map();
    const ids: string[] = [];
    const loads: Promise<CSSStyleSheet>[] = [];
    for (const id of modules) {
      const resource = catalog.resources.get(id);
      if (resource?.kind === 'module') {
        if (!order.has(id)) order.set(id, undefined);
        ids.push(id);
        loads.push(loadModule(target, resource));
      }
    }
    ready = finishModuleLoads(target, onLazy ? undefined : rootId, ids, loads, state);
  }
  if (onLazy) {
    const finish = (): Promise<void> | undefined => onLazy(rootId, target, catalog, closure, state, host!, linkElements);
    return ready ? ready.then(finish) : finish();
  }
  if (!ready) markClosureComplete(state, rootId);
  return ready;
}
