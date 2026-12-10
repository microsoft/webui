// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  adoptPreparedSheets,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  listenLink,
  performanceNow,
  supportsConstructableStylesheets,
} from './sheet-adopt.js';
export {
  adoptPreparedSheets,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
  listenLink,
  performanceNow,
  supportsConstructableStylesheets,
} from './sheet-adopt.js';
import {
  isStylesheetRelation,
  templateHasMarkup,
  templateHtmlMayContainLink,
  templateHtmlMayContainStyles,
  getTemplateStylesheets,
  type TemplateStylesheetDescriptor,
} from '../template-content.js';
import type { TemplateBlockMeta, TemplateMeta } from '../template-types.js';
import type { ComponentStyles } from './styles.js';
import { catalogFor } from './style-catalog.js';
import { resolveAsset } from '../asset-base.js';
import { speculativeTemplates, waitForLoad } from '../speculation.js';

declare const __WEBUI_DEV__: boolean;

interface LinkStyleFailure {
  readonly href: string;
  readonly r: string;
}

interface TemplateLinkStyleState {
  readonly d: readonly TemplateStylesheetDescriptor[];
  /** Active preload `<link>` elements. */
  p?: HTMLLinkElement[];
  /** Earliest preload start timestamp. */
  t?: number;
  ready: Promise<void>;
  /** Settled preload failure entries. */
  res?: readonly (LinkStyleFailure | undefined)[];
  /** Constructed sheets when promotable. */
  sh?: CSSStyleSheet[];
}

interface SpeculativeStylesheetPreload {
  /** Claimed by a mount. */
  c: boolean;
  /** Cleanup timeout handle. */
  tm?: ReturnType<typeof setTimeout>;
  /** Preload failure recorded when settled. */
  f?: LinkStyleFailure;
  readonly l: HTMLLinkElement;
  readonly r: Promise<LinkStyleFailure | undefined>;
  /** Whether `r` has settled. */
  s: boolean;
  readonly t: number;
}

interface InstalledGuard {
  readonly e: boolean;
  readonly r: () => void;
  readonly s: HTMLStyleElement;
}

interface DeferredContentCallbacks {
  readonly afterAppend?: () => void;
  readonly beforeAppend?: () => void;
  readonly hasAuthorHydrationLifecycle?: boolean;
  readonly run?: (append: () => void) => void;
  readonly failed?: (error: Error) => void;
  readonly guarded?: () => void;
  readonly settled?: () => void;
}

/**
 * One compiler-owned component stylesheet URL within a Document.
 */
interface ComponentLinkRecord {
  /** Authorized via unredirected native ResourceTiming. */
  a: boolean;
  /** Timing window opened by the first use. */
  t: number;
  sh?: CSSStyleSheet;
  /** Loaded, authorized link held weakly for promotion. */
  src?: WeakRef<HTMLLinkElement>;
  /** Ruled unpromotable for this Document's response. */
  u: boolean;
  /** Some root has already mounted this URL. */
  m: boolean;
}

const READY = Promise.resolve();
const NO_DESCRIPTORS: readonly TemplateStylesheetDescriptor[] = Object.freeze([]);

/**
 * Prepare known resources without importing or mounting a component/template body.
 *
 * `priority: 'low'` prepares them speculatively (see `preloadComponentAssetStyles`).
 */
export function prepareComponentStyleRoots(
  roots: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  const catalog = catalogFor(document);
  let hrefs: Set<string> | undefined;
  for (let i = 0; i < roots.length; i++) {
    const closure = catalog.closures.get(roots[i]);
    if (!closure) continue;
    for (let j = 0; j < closure.length; j++) {
      const resource = catalog.resources.get(closure[j]);
      if (resource?.kind === 'link') (hrefs ??= new Set()).add(resource.href);
    }
  }
  return hrefs ? preloadComponentAssetStyles([...hrefs], priority) : undefined;
}
const NO_LINK_STYLE_STATE: TemplateLinkStyleState = {
  d: NO_DESCRIPTORS,
  ready: READY,
};
const CSS_IMPORT_RULE = 3;
const STYLESHEET_PREPARATION_TIMEOUT_MS = 3_000;
const SPECULATIVE_PRELOAD_TTL_MS = 3_000;
const GUARD_CSS =
  '@layer{:host{transition:none!important;visibility:hidden!important}}';
type ComponentGuardCancel = () => void;
/** `state`: 0 = started, 1 = ended (other guards remain), 2 = ended (last guard). */
type LinkGuardHook = (host: HTMLElement, state: number, error?: Error) => void;

let onLinkGuard: LinkGuardHook | undefined;

/** Wire Link visibility-guard notifications into render completion. */
export function setLinkGuardHook(hook?: LinkGuardHook): void {
  onLinkGuard = hook;
}

const templateLinkStyles = new WeakMap<TemplateBlockMeta, TemplateLinkStyleState>();
const activeStyleMounts = new WeakMap<ShadowRoot, (discardRoot?: boolean) => void>();
const activeComponentGuards = new WeakMap<HTMLElement, ComponentGuardCancel[]>();
const authorStyleTemplates = new WeakMap<TemplateMeta, boolean>();
/**
 * Per-Document state for compiler-owned component links, keyed by resolved
 * stylesheet URL. Component links carry no media or request attributes, so
 * the URL is the whole parse input.
 *
 * Entries describe the Document's memory-cached response and live as long as
 * its style catalog, which never removes a resource, so the map is bounded by
 * the distinct Link resources the page has mounted. They hold no DOM strongly.
 * Dropping an entry would send the next mount back to a native load that can
 * no longer be authorized: memory cache hits add no new resource timing entry.
 */
const componentLinkRecords = new WeakMap<Document, Map<string, ComponentLinkRecord>>();
let speculativeStylesheetPreloads:
  | Map<string, SpeculativeStylesheetPreload | undefined>
  | undefined;

/**
 * Begin preparing Link-mode stylesheets for one compiled template.
 *
 * A template that a speculative lazy load registered prepares them at low
 * priority, once the window has loaded; a mount that needs them sooner
 * prepares them itself.
 */
export function prepareTemplateLinkStyles(
  meta: TemplateBlockMeta,
): Promise<void> | undefined {
  let priority: RequestPriority | undefined;
  if (speculativeTemplates.has(meta) && !templateLinkStyles.has(meta)) {
    if (
      templateHtmlMayContainLink(meta.h)
      && waitForLoad(() => { void prepareTemplateLinkStyles(meta); })
    ) return undefined;
    priority = 'low';
  }
  const ready = getTemplateLinkStyleState(meta, priority).ready;
  return ready === READY ? undefined : ready;
}

/** Prepare every Link-mode stylesheet in a template registration payload. */
export function prepareRegisteredLinkStyles(
  templates: Record<string, TemplateMeta>,
): Promise<void> | undefined {
  let pending: Promise<void>[] | undefined;
  for (const name in templates) {
    if (!Object.hasOwn(templates, name)) continue;
    const ready = prepareTemplateLinkStyles(templates[name]);
    if (ready) (pending ??= []).push(ready);
  }
  return pending ? Promise.all(pending).then(() => {}) : undefined;
}

/** Prepare every Link-mode component stylesheet in a registered catalog. */
export function prepareComponentStyleLinks(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  if (styles.strategy !== 'link') return undefined;
  const installed = resident?.();
  let hrefs: Set<string> | undefined;
  for (const id in styles.resources) {
    const resource = styles.resources[id];
    if (resource.kind === 'link' && !installed?.has(id)) (hrefs ??= new Set()).add(resource.href);
  }
  return hrefs ? preloadComponentAssetStyles([...hrefs]) : undefined;
}

/**
 * Start compiler-owned component asset styles before importing the root module.
 *
 * Every caller passes compiler-emitted hrefs from style catalogs or component
 * asset manifests, which are relative to the asset base. One preload per URL
 * is shared until it is claimed or expires.
 *
 * `priority: 'low'` marks speculative preloads: they start once the window
 * has loaded, and until then the result has nothing to wait for.
 */
export function preloadComponentAssetStyles(
  hrefs: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  if (hrefs.length === 0 || !supportsConstructableStylesheets()) return undefined;
  if (
    priority === 'low'
    && waitForLoad(() => { void preloadComponentAssetStyles(hrefs, priority); })
  ) return undefined;

  const preloads = (speculativeStylesheetPreloads ??= new Map());
  let pending: Promise<LinkStyleFailure | undefined>[] | undefined;
  for (let i = 0; i < hrefs.length; i++) {
    if (hrefs[i].length === 0) continue;
    const href = resolveAsset(hrefs[i]);
    const existing = preloads.get(href);
    if (existing) {
      (pending ??= []).push(existing.r);
      continue;
    }
    // SSR emits equivalent document preloads before the client registry is
    // initialized. Reusing them avoids a second request when the router
    // announces the initial component catalog.
    if (hasDocumentStylesheetPreload(href)) continue;

    const link = createStylesheetPreload(href, undefined, priority);
    const startedAt = performanceNow();
    const preload: SpeculativeStylesheetPreload = {
      c: false,
      l: link,
      r: waitForStylesheetPreload(link, href),
      s: false,
      t: startedAt,
    };
    // Registered first, so every awaiting caller observes the settled state.
    void preload.r.then(failure => {
      preload.s = true;
      preload.f = failure;
    });
    preloads.set(href, preload);
    (pending ??= []).push(preload.r);
    preload.tm = setTimeout(() => {
      releaseStylesheetPreload(link);
    }, SPECULATIVE_PRELOAD_TTL_MS);
  }
  return pending ? Promise.all(pending).then(() => {}) : undefined;
}

/** Return an already-promoted or promotable shared sheet for one component link URL. */
export function promotedComponentLinkSheet(owner: Document, href: string): CSSStyleSheet | undefined {
  const record = componentLinkRecords.get(owner)?.get(href);
  return record && (record.sh ?? promoteSource(record));
}

/**
 * Adopt shared sheets for the resolved component link URLs a root still needs.
 *
 * An href qualifies once an earlier root mounted it and its sheet exists or
 * can be promoted from that root's loaded, authorized link. Returns false
 * without touching the root otherwise; the caller then installs native links.
 */
export function adoptPromotedComponentLinks(
  root: ShadowRoot,
  hrefs: readonly string[],
  flags = 0,
): boolean {
  if (hrefs.length === 0) return false;
  const owner = root.ownerDocument;
  const sheets = new Array<CSSStyleSheet>(hrefs.length);
  for (let i = 0; i < hrefs.length; i++) {
    const sheet = promotedComponentLinkSheet(owner, hrefs[i]);
    if (!sheet) return false;
    sheets[i] = sheet;
  }
  return adoptPreparedSheets(root, sheets, flags);
}

/** Whether this document previously ruled out promotion for this URL. */
export function isNativeOnlyComponentLink(owner: Document, href: string): boolean {
  const record = componentLinkRecords.get(owner)?.get(href);
  return record?.m === true && record.u;
}

/** Skip settling a ready native-only link if no speculative load needs release. */
export function isSettledNativeComponentLink(link: HTMLLinkElement, href: string): boolean {
  return link.href === href && link.sheet !== null && !speculativeStylesheetPreloads?.has(href);
}

/**
 * Settle compiler-owned component links for one client Shadow root.
 */
export function installComponentLinkStyles(
  host: HTMLElement,
  root: ShadowRoot,
  links: readonly HTMLLinkElement[],
  flags = 0,
  timingStartedAt = performanceNow(),
): void {
  if (links.length === 0 || !supportsConstructableStylesheets()) return;

  let preloadsSettled = true;
  let preloadFailed = false;
  const preloads: SpeculativeStylesheetPreload[] = [];
  for (let i = 0; i < links.length; i++) {
    // `link.href` is already the absolute, serialized URL that keys the map.
    const speculative = speculativeStylesheetPreloads?.get(links[i].href);
    if (!speculative) continue;
    speculative.c = true;
    preloads.push(speculative);
    timingStartedAt = Math.min(timingStartedAt, speculative.t);
    if (!speculative.s) preloadsSettled = false;
    else if (speculative.f) preloadFailed = true;
  }

  const records = componentLinkRecordsFor(root.ownerDocument, links);
  let share = true;
  for (let i = 0; i < records.length; i++) {
    if (records[i].m) continue;
    records[i].m = true;
    records[i].t = timingStartedAt;
    share = false;
  }
  if ((flags & COMPONENT_LINKS_EAGER) !== 0) share = true;

  const releasePreloads = (): void => {
    for (const preload of preloads) releaseStylesheetPreload(preload.l);
  };

  // Memory-cached links expose their native sheets on insertion. Settle them
  // before the template is wired: nothing paints in between, so no guard or
  // load wait is needed, and later mounts in this pass can share the result.
  if (preloadsSettled && hasLoadedSheets(links)) {
    if (!preloadFailed) {
      authorizeLoadedLinks(links, records, timingStartedAt);
      if (share) {
        shareLoadedLinks(root, links, records, flags);
      }
    }
    releasePreloads();
    return;
  }

  const guard = installGuard(host, root);
  const settled = new Uint8Array(links.length);
  const listeners = new Array<EventListener>(links.length);
  let remaining = 0;
  let cancelled = false;
  let tracked = false;

  const reveal = (error?: Error, aborted?: boolean): void => {
    if (cancelled) return;
    cancelled = true;
    for (let i = 0; i < links.length; i++) removeLinkListener(links[i], listeners[i]);
    releasePreloads();
    let state = 1;
    if (tracked && !aborted) {
      const list = activeComponentGuards.get(host);
      const index = list ? list.indexOf(cancel) : -1;
      if (index >= 0) list!.splice(index, 1);
      if (!list?.length) {
        activeComponentGuards.delete(host);
        state = 2;
      }
    }
    guard.r();
    if (tracked && !aborted) onLinkGuard?.(host, state, error);
  };
  const cancel = (): void => { reveal(undefined, true); };
  const fail = (index: number): void => {
    reveal(reportStylesheetFailure(host, links[index].href));
  };
  const complete = (preloadErrored: boolean): void => {
    if (cancelled) return;
    if (!preloadErrored) {
      authorizeLoadedLinks(links, records, timingStartedAt);
      if (share) shareLoadedLinks(root, links, records, flags & ~COMPONENT_ROOT_FRESH);
    }
    reveal();
  };
  const finish = (): void => {
    if (cancelled || remaining !== 0) return;
    if (!preloads.length) {
      complete(false);
      return;
    }
    void Promise.all(preloads.map(p => p.r)).then(results => {
      complete(results.some(Boolean));
    });
  };
  const settle = (index: number): void => {
    if (cancelled || settled[index] !== 0) return;
    settled[index] = 1;
    remaining -= 1;
    removeLinkListener(links[index], listeners[index]);
    finish();
  };

  for (let i = 0; i < links.length; i++) {
    if (!requiresNativeLoad(links[i]) || links[i].sheet) {
      settled[i] = 1;
      continue;
    }
    remaining += 1;
    listeners[i] = addLinkListener(links[i], i, settle, fail);
  }
  if (remaining === 0 && !preloads.length) {
    complete(false);
    return;
  }
  tracked = true;
  const list = activeComponentGuards.get(host);
  if (list) {
    list.push(cancel);
  } else {
    activeComponentGuards.set(host, [cancel]);
    onLinkGuard?.(host, 0);
  }
  if (remaining === 0) finish();
}

/**
 * Whether any block of a template may add its own `<style>` or `<link>`.
 *
 * Roots with such styles promote compiler-owned links on first use, so every
 * instance adopts the shared sheet and cascades it after the tree's styles.
 */
export function templateMayContainAuthorStyles(meta: TemplateMeta): boolean {
  let result = authorStyleTemplates.get(meta);
  if (result !== undefined) return result;
  result = templateHasMarkup(meta, templateHtmlMayContainStyles);
  authorStyleTemplates.set(meta, result);
  return result;
}

/** Return whether a template can create a stylesheet link after bindings run. */
export function templateMayContainLinkStyles(meta: TemplateBlockMeta): boolean {
  return getTemplateLinkStyleState(meta) !== NO_LINK_STYLE_STATE;
}

/**
 * Adopt previously authorized Link-mode sheets or guard the original links
 * before a client shadow template is appended to its live root.
 */
export function installTemplateLinkStyles(
  host: HTMLElement,
  meta: TemplateMeta,
  shadowRoot: ShadowRoot | null,
  stagingRoot: ParentNode,
  targets: readonly (Node | undefined)[],
  deferredCallbacks?: DeferredContentCallbacks,
): boolean {
  if (!shadowRoot) return false;
  const root = shadowRoot;

  const links = collectStylesheetLinks(stagingRoot);
  if (links.length === 0) return false;
  activeStyleMounts.get(root)?.();
  const state = getTemplateLinkStyleState(meta);
  let nativeOnly =
    hasBoundStylesheetLink(links, targets) ||
    hasEventStylesheetLink(meta, state.d);
  if (
    !nativeOnly &&
    state.sh &&
    !deferredCallbacks?.hasAuthorHydrationLifecycle &&
    !hasAuthorStyle(root, stagingRoot)
  ) {
    if (state.sh.length === links.length && adoptPreparedSheets(root, state.sh)) {
      deactivatePromotedLinks(links);
      return false;
    }
    nativeOnly = true;
  }

  const settled = new Uint8Array(links.length);
  const listeners = new Array<EventListener>(links.length);
  const mountStartedAt = performanceNow();
  const timingStartedAt = state.t === undefined
    ? mountStartedAt
    : Math.min(state.t, mountStartedAt);
  let remaining = 0;
  for (let i = 0; i < links.length; i++) {
    if (requiresNativeLoad(links[i])) {
      remaining += 1;
    } else {
      settled[i] = 1;
    }
  }
  if (remaining === 0) return false;
  let failed = false;
  let cancelled = false;
  let contentAppended = false;
  let deferContent = false;
  let guardStyle: HTMLStyleElement | undefined;
  let releaseGuard: (() => void) | undefined;

  const unlistenAll = (): void => {
    for (let i = 0; i < links.length; i++) removeLinkListener(links[i], listeners[i]);
  };
  const clearActiveMount = (): void => {
    if (activeStyleMounts.get(root) === cancel) activeStyleMounts.delete(root);
  };

  const settle = (index: number): void => {
    if (cancelled || failed || settled[index] !== 0) return;
    settled[index] = 1;
    remaining -= 1;
    removeLinkListener(links[index], listeners[index]);
    if (remaining === 0) finishMount(true);
  };

  const fail = (index: number): void => {
    if (cancelled || failed) return;
    failed = true;
    nativeOnly = true;
    unlistenAll();
    removeStylesheetPreloads(state);
    const result = state.d.length === links.length ? state.res?.[index] : undefined;
    finishMount(false, reportStylesheetFailure(host, result?.href || links[index].href, result?.r));
  };

  function rearmChangedLinks(previousKeys: readonly string[]): boolean {
    let rearmed = false;
    for (let i = 0; i < links.length; i++) {
      if (previousKeys[i] === nativeLoadKey(links[i])) continue;
      removeLinkListener(links[i], listeners[i]);
      if (!requiresNativeLoad(links[i])) {
        settled[i] = 1;
        continue;
      }
      settled[i] = 0;
      remaining += 1;
      listeners[i] = addLinkListener(links[i], i, settle, fail);
      rearmed = true;
    }
    return rearmed;
  }

  function finishMount(reconcileLinks: boolean, failure?: Error): void {
    const finish = (): void => {
      if (failure) deferredCallbacks?.failed?.(failure);
      commitMount(reconcileLinks);
    };
    if (deferredCallbacks?.run) deferredCallbacks.run(finish);
    else finish();
  }

  function commitMount(reconcileLinks: boolean): void {
    if (deferContent && !contentAppended) {
      const loadKeys = reconcileLinks ? captureNativeLoadKeys(links) : undefined;
      deferredCallbacks?.beforeAppend?.();
      if (loadKeys && rearmChangedLinks(loadKeys)) return;
      contentAppended = true;
      while (stagingRoot.firstChild) root.appendChild(stagingRoot.firstChild);
      try {
        deferredCallbacks?.afterAppend?.();
      } finally {
        finishStyleMount();
      }
      return;
    }
    finishStyleMount();
  }

  function finishStyleMount(): void {
    const hasAuthoredStyle = !nativeOnly && hasAuthorStyle(root, stagingRoot, guardStyle);
    releaseGuard?.();
    releaseGuard = undefined;
    removeStylesheetPreloads(state);
    clearActiveMount();
    if (!cancelled && !nativeOnly && !hasAuthoredStyle && state.d.length === links.length) {
      const sheets = state.sh ?? constructNativeStylesheets(links, state.d, timingStartedAt);
      if (sheets && adoptPreparedSheets(root, (state.sh = sheets))) {
        deactivatePromotedLinks(links);
      } else {
        nativeOnly = true;
      }
    }
    deferredCallbacks?.settled?.();
  }

  const cancel = (discardRoot = false): void => {
    if (cancelled) return;
    cancelled = true;
    unlistenAll();
    releaseGuard?.();
    releaseGuard = undefined;
    removeStylesheetPreloads(state);
    if (discardRoot) root.replaceChildren();
    clearActiveMount();
    if (!discardRoot) deferredCallbacks?.settled?.();
  };
  activeStyleMounts.set(root, cancel);

  const guard = installGuard(host, root);
  guardStyle = guard.s;
  releaseGuard = guard.r;
  deferContent = !guard.e;
  deferredCallbacks?.guarded?.();
  for (let i = 0; i < links.length; i++) {
    if (settled[i] === 0) listeners[i] = addLinkListener(links[i], i, settle, fail);
  }

  if (deferContent) {
    for (const link of links) root.appendChild(link);
  }
  return deferContent;
}

/** Cancel pending Link-mode guards and mounts before a host is destroyed. */
export function cancelTemplateLinkStyleMount(
  root: ShadowRoot | null,
  host?: HTMLElement,
): boolean {
  const list = host ? activeComponentGuards.get(host) : undefined;
  if (list) {
    activeComponentGuards.delete(host!);
    for (let i = 0; i < list.length; i++) list[i]();
  }
  const cancel = root ? activeStyleMounts.get(root) : undefined;
  if (!cancel) return false;
  cancel(true);
  return true;
}

/**
 * Resolve CSS `url()` values against the external stylesheet location.
 *
 * Chromium currently ignores the `CSSStyleSheet` constructor's `baseURL`
 * option. Returning `undefined` selects the native link fallback when a value
 * cannot be rewritten without changing CSS token semantics.
 */
export function rewriteCssUrls(
  cssText: string,
  stylesheetHref: string,
): string | undefined {
  // Most rules contain neither a URL function nor an escape; the scan below
  // could only return them unchanged.
  if (!hasCssUrlCandidate(cssText)) return cssText;
  let quote = 0;
  let output = '';
  let copiedThrough = 0;
  for (let i = 0; i < cssText.length; i++) {
    const code = cssText.charCodeAt(i);
    if (quote !== 0) {
      if (code === 92) {
        i += 1;
      } else if (code === quote) {
        quote = 0;
      }
      continue;
    }
    if (code === 34 || code === 39) {
      quote = code;
      continue;
    }
    if (code === 47 && cssText.charCodeAt(i + 1) === 42) {
      i = skipComment(cssText, i + 2);
      continue;
    }
    if (code === 92) return undefined;
    if (
      matchesCssFunction(cssText, i, 'image-set') ||
      matchesCssFunction(cssText, i, '-webkit-image-set')
    ) {
      return undefined;
    }
    if (!matchesCssFunction(cssText, i, 'url')) continue;

    const token = readUrlToken(cssText, i + 3);
    if (!token) return undefined;
    const [valueStart, valueEnd, closeIndex, tokenQuote] = token;
    const value = cssText.slice(valueStart, valueEnd);
    if (value.length > 0 && value.charCodeAt(0) !== 35) {
      let resolved: string;
      try {
        resolved = new URL(value, stylesheetHref).href;
      } catch {
        return undefined;
      }
      output += cssText.slice(copiedThrough, valueStart);
      output += tokenQuote
        ? escapeCssString(resolved, tokenQuote)
        : `"${escapeCssString(resolved, 34)}"`;
      copiedThrough = valueEnd;
    }
    i = closeIndex;
  }
  if (copiedThrough === 0) return cssText;
  output += cssText.slice(copiedThrough);
  return output;
}

function getTemplateLinkStyleState(
  meta: TemplateBlockMeta,
  priority?: RequestPriority,
): TemplateLinkStyleState {
  const cached = templateLinkStyles.get(meta);
  if (cached) return cached;

  if (!templateHtmlMayContainLink(meta.h)) {
    templateLinkStyles.set(meta, NO_LINK_STYLE_STATE);
    return NO_LINK_STYLE_STATE;
  }

  const descriptors = getTemplateStylesheets(meta);
  if (!descriptors) {
    templateLinkStyles.set(meta, NO_LINK_STYLE_STATE);
    return NO_LINK_STYLE_STATE;
  }
  const state: TemplateLinkStyleState = {
    d: descriptors,
    ready: READY,
  };
  templateLinkStyles.set(meta, state);
  if (descriptors.length === 0) return state;

  if (!supportsConstructableStylesheets()) {
    state.res = fallbackResults(descriptors, 'constructable stylesheets unavailable');
    return state;
  }

  const pending = new Array<Promise<LinkStyleFailure | undefined>>(descriptors.length);
  for (let i = 0; i < descriptors.length; i++) {
    pending[i] = warmStylesheet(descriptors[i], state, priority);
  }
  state.ready = Promise.all(pending).then(results => {
    state.res = results;
  });
  return state;
}

function removeStylesheetPreloads(state: TemplateLinkStyleState): void {
  const preloads = state.p;
  if (!preloads) return;
  state.p = undefined;
  void state.ready.then(() => {
    for (let i = 0; i < preloads.length; i++) {
      releaseStylesheetPreload(preloads[i]);
    }
  });
}

function warmStylesheet(
  descriptor: TemplateStylesheetDescriptor,
  state: TemplateLinkStyleState,
  priority?: RequestPriority,
): Promise<LinkStyleFailure | undefined> {
  const href = resolveHref(descriptor.href);
  const fallbackReason = unsupportedLinkReason(descriptor);
  const speculative = speculativeStylesheetPreloads?.get(href);
  if (fallbackReason) {
    if (speculative && !speculative.c) {
      releaseStylesheetPreload(speculative.l);
    }
    return Promise.resolve({ href, r: fallbackReason });
  }

  if (speculative && hasDefaultPreloadAttributes(descriptor)) {
    speculative.c = true;
    trackStylesheetPreload(state, speculative.l, speculative.t);
    return speculative.r;
  }
  if (speculative && !speculative.c) {
    releaseStylesheetPreload(speculative.l);
  }

  const preload = createStylesheetPreload(href, descriptor, priority);
  const startedAt = performanceNow();
  trackStylesheetPreload(state, preload, startedAt);
  return waitForStylesheetPreload(preload, href);
}

function createStylesheetPreload(
  href: string,
  descriptor?: TemplateStylesheetDescriptor,
  priority?: RequestPriority,
): HTMLLinkElement {
  const preload = document.createElement('link');
  preload.rel = 'preload';
  preload.as = 'style';
  preload.href = href;
  // Speculative preloads must not compete with the page's own requests.
  if (priority === 'low') preload.fetchPriority = priority;
  if (descriptor?.co !== null && descriptor?.co !== undefined) {
    preload.crossOrigin = descriptor.co;
  }
  if (descriptor?.int) preload.integrity = descriptor.int;
  if (descriptor?.rp) {
    preload.referrerPolicy = descriptor.rp;
  }
  return preload;
}

function waitForStylesheetPreload(
  preload: HTMLLinkElement,
  href: string,
): Promise<LinkStyleFailure | undefined> {
  return new Promise(resolve => {
    let settled = false;
    const finish = (reason?: string): void => {
      if (settled) return;
      settled = true;
      clearTimeout(timeout);
      preload.onload = null;
      preload.onerror = null;
      resolve(reason ? { href, r: reason } : undefined);
    };
    const timeout = setTimeout(() => {
      finish('preload timeout');
    }, STYLESHEET_PREPARATION_TIMEOUT_MS);
    preload.onload = () => finish();
    preload.onerror = () => finish('preload failed');
    try {
      document.head.appendChild(preload);
    } catch (error) {
      finish(error instanceof Error ? error.message : String(error));
    }
  });
}

function trackStylesheetPreload(
  state: TemplateLinkStyleState,
  preload: HTMLLinkElement,
  startedAt: number,
): void {
  (state.p ??= []).push(preload);
  state.t = state.t === undefined
    ? startedAt
    : Math.min(state.t, startedAt);
}

function releaseStylesheetPreload(preload: HTMLLinkElement): void {
  const speculative = speculativeStylesheetPreloads?.get(preload.href);
  if (speculative?.l === preload) {
    if (speculative.tm !== undefined) {
      clearTimeout(speculative.tm);
    }
    speculativeStylesheetPreloads?.delete(preload.href);
  }
  preload.remove();
}

function hasDocumentStylesheetPreload(href: string): boolean {
  const candidates = document.head.querySelectorAll?.<HTMLLinkElement>(
    'link[rel="preload"][as="style"]',
  );
  return candidates ? [...candidates].some(c => resolveHref(c.href) === href) : false;
}

function hasDefaultPreloadAttributes(
  descriptor: TemplateStylesheetDescriptor,
): boolean {
  return (
    descriptor.co === null &&
    descriptor.int.length === 0 &&
    descriptor.rp.length === 0
  );
}

function fallbackResults(
  descriptors: readonly TemplateStylesheetDescriptor[],
  reason: string,
): readonly LinkStyleFailure[] {
  return descriptors.map(d => ({ href: resolveHref(d.href), r: reason }));
}

function unsupportedLinkReason(
  descriptor: TemplateStylesheetDescriptor,
): string | undefined {
  const { dis, ttl, uns, inl, typ, rp } = descriptor;
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    const cause = inl ? 'mixed inline/external'
      : dis ? 'disabled'
      : ttl ? 'titled'
      : uns ? 'unsupported attributes'
      : typ && typ.toLowerCase() !== 'text/css' ? `type "${typ}"`
      : rp && !isReferrerPolicy(rp) ? 'unsupported referrerPolicy'
      : undefined;
    return cause && `${cause} requires native link`;
  }
  return (
    inl ||
    dis ||
    !!ttl ||
    uns ||
    (!!typ && typ.toLowerCase() !== 'text/css') ||
    (!!rp && !isReferrerPolicy(rp))
  ) ? 'native' : undefined;
}

function resolveHref(href: string, base: string = document.baseURI): string {
  try {
    return new URL(href, base).href;
  } catch {
    return href;
  }
}

function collectStylesheetLinks(root: ParentNode): HTMLLinkElement[] {
  return [...root.querySelectorAll<HTMLLinkElement>('link[rel]')].filter(isStylesheetLink);
}

function addLinkListener(
  link: HTMLLinkElement,
  index: number,
  onLoad: (index: number) => void,
  onError: (index: number) => void,
): EventListener {
  const listener: EventListener = event => (event.type === 'load' ? onLoad : onError)(index);
  listenLink(link, listener);
  return listener;
}

function removeLinkListener(link: HTMLLinkElement, listener?: EventListener): void {
  if (listener) listenLink(link, listener, true);
}

function requiresNativeLoad(link: HTMLLinkElement): boolean {
  if (!isStylesheetLink(link) || link.disabled) return false;
  const type = link.type.toLowerCase();
  return type.length === 0 || type === 'text/css';
}

function isStylesheetLink(link: HTMLLinkElement): boolean {
  return isStylesheetRelation(link) && link.hasAttribute('href');
}

function captureNativeLoadKeys(links: readonly HTMLLinkElement[]): readonly string[] {
  return links.map(nativeLoadKey);
}

function nativeLoadKey(link: HTMLLinkElement): string {
  return `${+link.disabled}\0${link.rel}\0${link.href}\0${link.type}\0${link.crossOrigin ?? ''}\0${link.integrity}\0${link.referrerPolicy}`;
}

function deactivatePromotedLinks(links: readonly HTMLLinkElement[]): void {
  for (const link of links) link.disabled = true;
}

function hasBoundStylesheetLink(
  links: readonly HTMLLinkElement[],
  targets: readonly (Node | undefined)[],
): boolean {
  return targets.some(node => links.includes(node as HTMLLinkElement));
}

function hasEventStylesheetLink(
  meta: TemplateMeta,
  descriptors: readonly TemplateStylesheetDescriptor[],
): boolean {
  return meta.eg?.some(group =>
    group[1].some(binding => descriptors.some(d => d.idx === binding[2])),
  ) ?? false;
}

function constructNativeStylesheets(
  links: readonly HTMLLinkElement[],
  descriptors: readonly TemplateStylesheetDescriptor[],
  mountStartedAt: number,
): CSSStyleSheet[] | undefined {
  const sheets = new Array<CSSStyleSheet>(links.length);
  for (let i = 0; i < links.length; i++) {
    const link = links[i];
    if (unsupportedLinkReason(descriptors[i])) return undefined;
    if (!hasUnredirectedNativeTiming(link, mountStartedAt)) return undefined;
    const sheet = constructReadableSheet(link, descriptors[i].med);
    if (!sheet) return undefined;
    sheets[i] = sheet;
  }
  return sheets;
}

function hasLoadedSheets(links: readonly HTMLLinkElement[]): boolean {
  return links.every(link => !requiresNativeLoad(link) || !!link.sheet);
}

function componentLinkRecordsFor(
  owner: Document,
  links: readonly HTMLLinkElement[],
): ComponentLinkRecord[] {
  let records = componentLinkRecords.get(owner);
  if (!records) {
    records = new Map();
    componentLinkRecords.set(owner, records);
  }
  const result = new Array<ComponentLinkRecord>(links.length);
  for (let i = 0; i < links.length; i++) {
    const href = links[i].href;
    let record = records.get(href);
    if (!record) {
      record = {
        a: false,
        t: Infinity,
        u: false,
        m: false,
      };
      records.set(href, record);
    }
    result[i] = record;
  }
  return result;
}

/** Record which loaded links prove their Document's response is promotable. */
function authorizeLoadedLinks(
  links: readonly HTMLLinkElement[],
  records: readonly ComponentLinkRecord[],
  timingStartedAt: number,
): void {
  for (let i = 0; i < links.length; i++) {
    const record = records[i];
    if (!record.a && !record.u) {
      record.a = hasUnredirectedNativeTiming(
        links[i],
        Math.min(timingStartedAt, record.t),
      );
      if (!record.a) record.u = true;
    }
    if (
      record.a &&
      !record.u &&
      !record.sh &&
      !record.src?.deref()?.sheet &&
      links[i].sheet
    ) {
      record.src = new WeakRef(links[i]);
    }
  }
}

/** Adopt the shared sheets for loaded links, promoting each URL at most once. */
function shareLoadedLinks(
  root: ShadowRoot,
  links: readonly HTMLLinkElement[],
  records: readonly ComponentLinkRecord[],
  flags: number,
): boolean {
  const sheets = new Array<CSSStyleSheet>(links.length);
  for (let i = 0; i < links.length; i++) {
    const record = records[i];
    const sheet =
      record.sh ??
      (links[i].sheet ? promoteLink(record, links[i]) : promoteSource(record));
    if (!sheet) return false;
    sheets[i] = sheet;
  }
  if (!adoptPreparedSheets(root, sheets, flags)) return false;
  deactivatePromotedLinks(links);
  return true;
}

function promoteSource(record: ComponentLinkRecord): CSSStyleSheet | undefined {
  const source = record.src?.deref();
  if (!source?.sheet) {
    record.src = undefined;
    return undefined;
  }
  return promoteLink(record, source);
}

/** Construct the shared sheet from an authorized link's native CSSOM. */
function promoteLink(
  record: ComponentLinkRecord,
  link: HTMLLinkElement,
): CSSStyleSheet | undefined {
  if (record.sh) return record.sh;
  if (!record.a || record.u) return undefined;
  const sheet = constructReadableSheet(link);
  record.src = undefined;
  if (!sheet) {
    record.u = true;
    return undefined;
  }
  record.sh = sheet;
  return sheet;
}

/** Build a sheet from a native load already authorized by the caller. */
function constructReadableSheet(link: HTMLLinkElement, media?: string): CSSStyleSheet | undefined {
  const cssText = readStylesheetText(link);
  if (cssText === undefined) return undefined;
  const options: CSSStyleSheetInit = { baseURL: link.href };
  if (media) options.media = media;
  try {
    const sheet = new CSSStyleSheet(options);
    sheet.replaceSync(cssText);
    return sheet;
  } catch {
    return undefined;
  }
}

function readStylesheetText(link: HTMLLinkElement): string | undefined {
  const sheet = link.sheet;
  if (!sheet) return undefined;

  let rules: CSSRuleList;
  try {
    rules = sheet.cssRules;
  } catch {
    return undefined;
  }

  const rewritten = new Array<string>(rules.length);
  for (let i = 0; i < rules.length; i++) {
    const rule = rules[i];
    if (rule.type === CSS_IMPORT_RULE) return undefined;
    const cssText = rewriteCssUrls(rule.cssText, link.href);
    if (cssText === undefined) return undefined;
    rewritten[i] = cssText;
  }
  return rewritten.join('\n');
}

function hasUnredirectedNativeTiming(
  link: HTMLLinkElement,
  mountStartedAt: number,
): boolean {
  if (typeof performance?.getEntriesByName !== 'function') return false;

  const entries = performance.getEntriesByName(link.href, 'resource');
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i] as PerformanceResourceTiming & { readonly responseStatus?: number };
    if (entry.initiatorType !== 'link' || entry.startTime + 1 < mountStartedAt) continue;
    if (entry.redirectStart || entry.redirectEnd || entry.workerStart) return false;
    const status = entry.responseStatus;
    if (typeof status === 'number' && status !== 0) return status >= 200 && status < 300;
    return !!(entry.transferSize || entry.encodedBodySize || entry.decodedBodySize);
  }
  return false;
}

function hasAuthorStyle(
  root: ShadowRoot,
  stagingRoot: ParentNode,
  guard?: HTMLStyleElement,
): boolean {
  const mounted = root.querySelectorAll('style');
  for (let i = 0; i < mounted.length; i++) {
    if (mounted[i] !== guard) return true;
  }
  return stagingRoot.querySelector('style') !== null;
}

function installGuard(host: HTMLElement, root: ShadowRoot): InstalledGuard {
  const style = document.createElement('style');
  const nonce = window.__webui?.nonce;
  if (typeof nonce === 'string' && nonce) style.nonce = nonce;
  style.textContent = GUARD_CSS;
  root.prepend(style);
  let effective = false;
  try {
    effective = (style.sheet?.cssRules.length ?? 0) > 0;
  } catch {
    effective = false;
  }
  // Keep framework-owned declarations out of author-facing host markup when
  // the stronger first-layer shadow rule is available.
  const releaseInlineGuard = effective
    ? undefined
    : installInlineGuard(host);
  return {
    e: effective,
    r: () => {
      style.remove();
      releaseInlineGuard?.();
    },
    s: style,
  };
}

function guardProperty(
  style: CSSStyleDeclaration,
  property: string,
  guarded: string,
): () => void {
  const value = style.getPropertyValue(property);
  const priority = style.getPropertyPriority(property);
  style.setProperty(property, guarded, 'important');
  return () => {
    if (style.getPropertyValue(property) !== guarded || style.getPropertyPriority(property) !== 'important') return;
    if (value) style.setProperty(property, value, priority);
    else style.removeProperty(property);
  };
}

function installInlineGuard(host: HTMLElement): () => void {
  const hadStyleAttribute = host.hasAttribute('style');
  const restoreTransition = guardProperty(host.style, 'transition-property', 'none');
  const restoreVisibility = guardProperty(host.style, 'visibility', 'hidden');
  return () => {
    restoreVisibility();
    restoreTransition();
    if (!hadStyleAttribute && host.getAttribute('style') === '') {
      host.removeAttribute('style');
    }
  };
}

/**
 * Whether `rewriteCssUrls` must scan: any escape, or any `(` preceded
 * case-insensitively by `url` or `image-set` (covering `-webkit-image-set`),
 * including false positives inside strings and comments.
 */
function hasCssUrlCandidate(cssText: string): boolean {
  return /\\|(?:url|image-set)\(/i.test(cssText);
}

/** Compare the ASCII-lowercase name that ends at `end` without allocating. */
function endsWithCssName(cssText: string, end: number, name: string): boolean {
  const start = end - name.length;
  if (start < 0) return false;
  for (let i = 0; i < name.length; i++) {
    let code = cssText.charCodeAt(start + i);
    if (code >= 65 && code <= 90) code += 32;
    if (code !== name.charCodeAt(i)) return false;
  }
  return true;
}

function skipComment(cssText: string, start: number): number {
  const end = cssText.indexOf('*/', start);
  return end < 0 ? cssText.length : end + 1;
}

type UrlToken = readonly [valueStart: number, valueEnd: number, closeIndex: number, quote: number];

function readUrlToken(cssText: string, openIndex: number): UrlToken | undefined {
  let cursor = openIndex + 1;
  while (isCssWhitespace(cssText.charCodeAt(cursor))) cursor += 1;
  const quote = cssText.charCodeAt(cursor);
  if (quote === 34 || quote === 39) {
    const valueStart = cursor + 1;
    cursor = valueStart;
    while (cursor < cssText.length) {
      const code = cssText.charCodeAt(cursor);
      if (code === 92) return undefined;
      if (code === quote) break;
      cursor += 1;
    }
    if (cursor >= cssText.length) return undefined;
    const valueEnd = cursor;
    cursor += 1;
    while (isCssWhitespace(cssText.charCodeAt(cursor))) cursor += 1;
    if (cssText.charCodeAt(cursor) !== 41) return undefined;
    return [valueStart, valueEnd, cursor, quote];
  }

  const valueStart = cursor;
  while (cursor < cssText.length && cssText.charCodeAt(cursor) !== 41) {
    const code = cssText.charCodeAt(cursor);
    if (
      code === 34 ||
      code === 39 ||
      code === 40 ||
      code === 92 ||
      (code === 47 && cssText.charCodeAt(cursor + 1) === 42)
    ) {
      return undefined;
    }
    cursor += 1;
  }
  if (cursor >= cssText.length) return undefined;
  let valueEnd = cursor;
  while (valueEnd > valueStart && isCssWhitespace(cssText.charCodeAt(valueEnd - 1))) {
    valueEnd -= 1;
  }
  return [valueStart, valueEnd, cursor, 0];
}

function matchesCssFunction(
  cssText: string,
  start: number,
  name: string,
): boolean {
  const end = start + name.length;
  return (start === 0 || !isCssNameCode(cssText.charCodeAt(start - 1)))
    && cssText.charCodeAt(end) === 40
    && endsWithCssName(cssText, end, name);
}

function isCssWhitespace(code: number): boolean {
  return code === 9 || code === 10 || code === 12 || code === 13 || code === 32;
}

function escapeCssString(value: string, quote: number): string {
  return value.replace(quote === 34 ? /[\\"]/g : /[\\']/g, '\\$&');
}

function isCssNameCode(code: number): boolean {
  return (
    (code >= 48 && code <= 57) ||
    (code >= 65 && code <= 90) ||
    (code >= 97 && code <= 122) ||
    code === 45 ||
    code === 95 ||
    code >= 128
  );
}

function isReferrerPolicy(value: string): value is ReferrerPolicy {
  return /^(no-referrer(-when-downgrade)?|(strict-)?origin(-when-cross-origin)?|same-origin|unsafe-url)$/.test(value);
}

function reportStylesheetFailure(
  host: HTMLElement,
  href: string,
  reason?: string,
): Error {
  const message = `[WebUI] Stylesheet "${href}" failed to load for <${host.localName}>.`;
  console.error(reason ? `${message} (${reason})` : message);
  return new Error(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `${message} Check URL, network, or CSP.`
      : message,
  );
}
