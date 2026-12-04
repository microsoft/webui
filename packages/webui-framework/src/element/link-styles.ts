// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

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

interface LinkStyleFailure {
  readonly href: string;
  readonly reason: string;
}

interface TemplateLinkStyleState {
  readonly descriptors: readonly TemplateStylesheetDescriptor[];
  preloads?: HTMLLinkElement[];
  preloadStartedAt?: number;
  ready: Promise<void>;
  results?: readonly (LinkStyleFailure | undefined)[];
  sheets?: CSSStyleSheet[];
}

interface SpeculativeStylesheetPreload {
  claimed: boolean;
  cleanupTimer?: ReturnType<typeof setTimeout>;
  /** Preload result, recorded synchronously once `ready` settles. */
  failure?: LinkStyleFailure;
  readonly link: HTMLLinkElement;
  readonly ready: Promise<LinkStyleFailure | undefined>;
  settled: boolean;
  readonly startedAt: number;
}

interface ElementBinding {
  readonly element: Element;
}

interface InstalledGuard {
  readonly effective: boolean;
  readonly release: () => void;
  readonly style: HTMLStyleElement;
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
 *
 * The first root to mount the URL keeps its native link, so a component used
 * once pays no CSSOM serialization or second parse. A later root promotes the
 * authorized CSSOM of a loaded link once; every root after it adopts the
 * shared sheet without a link, guard, or load wait.
 */
interface ComponentLinkRecord {
  /** A native load of this URL passed `hasUnredirectedNativeTiming`. */
  authorized: boolean;
  /**
   * Timing window opened by the first use. Concurrent roots share its fetch,
   * so they authorize against it whichever load event settles first.
   */
  firstUseStartedAt: number;
  sheet?: CSSStyleSheet;
  /**
   * Loaded, authorized link that can be promoted without a new load. Held
   * weakly: the record lives as long as the Document, and the link would keep
   * its removed root and host reachable when no later root needs this URL.
   */
  source?: WeakRef<HTMLLinkElement>;
  /**
   * Promotion failed for this Document's response: it is not authorized, or
   * its CSS cannot be represented as a constructable sheet. Neither changes,
   * because memory-cache hits add no new timing entry.
   */
  unpromotable: boolean;
  /** Some root has already mounted this URL. */
  used: boolean;
}

/**
 * `installComponentLinkStyles` flag: promote a stylesheet on its first use.
 *
 * For roots whose cascade includes other author styles (a template's own
 * `<style>` or `<link>`, server-rendered content, or Light descendants), so
 * every instance adopts the same shared sheet.
 */
export const COMPONENT_LINKS_EAGER = 1;

/**
 * `installComponentLinkStyles` flag: the framework attached this ShadowRoot in
 * the current mount, so it cannot hold adopted sheets yet. Synchronous
 * adoption then writes `adoptedStyleSheets` without reading it; a read
 * materializes a per-root wrapper that lives as long as the root.
 */
export const COMPONENT_ROOT_FRESH = 2;

/**
 * `installComponentLinkStyles` flag: append promoted sheets after already-adopted
 * sheets in `root.adoptedStyleSheets`, preserving lazy activation cascade order.
 */
export const COMPONENT_LINKS_APPEND = 8;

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
  descriptors: NO_DESCRIPTORS,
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
  const names = Object.keys(templates);
  let pending: Promise<void>[] | undefined;
  for (let i = 0; i < names.length; i++) {
    const ready = prepareTemplateLinkStyles(templates[names[i]]);
    if (!ready) continue;
    (pending ??= []).push(ready);
  }
  return pending ? Promise.all(pending).then(ignorePromiseResults) : undefined;
}

/** Prepare every Link-mode component stylesheet in a registered catalog. */
export function prepareComponentStyleLinks(
  styles: ComponentStyles,
): Promise<void> | undefined {
  if (styles.strategy !== 'link') return undefined;
  const hrefs = new Set<string>();
  for (const id of Object.keys(styles.resources)) {
    const resource = styles.resources[id];
    if (resource.kind === 'link') hrefs.add(resource.href);
  }
  return preloadComponentAssetStyles([...hrefs]);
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
      (pending ??= []).push(existing.ready);
      continue;
    }
    // SSR emits equivalent document preloads before the client registry is
    // initialized. Reusing them avoids a second request when the router
    // announces the initial component catalog.
    if (hasDocumentStylesheetPreload(href)) continue;

    const link = createStylesheetPreload(href, undefined, priority);
    const startedAt = performanceNow();
    const preload: SpeculativeStylesheetPreload = {
      claimed: false,
      link,
      ready: waitForStylesheetPreload(link, href),
      settled: false,
      startedAt,
    };
    // Registered first, so every awaiting caller observes the settled state.
    void preload.ready.then(failure => {
      preload.settled = true;
      preload.failure = failure;
    });
    preloads.set(href, preload);
    (pending ??= []).push(preload.ready);
    preload.cleanupTimer = setTimeout(() => {
      releaseStylesheetPreload(link);
    }, SPECULATIVE_PRELOAD_TTL_MS);
  }
  return pending ? Promise.all(pending).then(ignorePromiseResults) : undefined;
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
  const records = componentLinkRecords.get(root.ownerDocument);
  if (!records || hrefs.length === 0) return false;
  const sheets = new Array<CSSStyleSheet>(hrefs.length);
  for (let i = 0; i < hrefs.length; i++) {
    const record = records.get(hrefs[i]);
    const sheet = record && (record.sheet ?? promoteSource(record));
    if (!sheet) return false;
    sheets[i] = sheet;
  }
  return adoptPreparedSheets(root, sheets, flags);
}

/** Whether this document previously ruled out promotion for this URL. */
export function isNativeOnlyComponentLink(owner: Document, href: string): boolean {
  const record = componentLinkRecords.get(owner)?.get(href);
  return record?.used === true && record.unpromotable;
}

/** Skip settling a ready native-only link if no speculative load needs release. */
export function isSettledNativeComponentLink(link: HTMLLinkElement, href: string): boolean {
  return link.href === href && link.sheet !== null && !speculativeStylesheetPreloads?.has(href);
}

/**
 * Settle compiler-owned component links for one client Shadow root.
 *
 * Component style links are installed before a client template is wired, so
 * they cannot use the staging-root path below. The first root to use an href
 * keeps its native link and only records whether that load is authorized,
 * unless `flags` has {@link COMPONENT_LINKS_EAGER}. Later roots promote the
 * authorized CSSOM once and adopt the shared sheet, disabling their links. A
 * root is guarded until its native links load and never switches
 * representation after it becomes visible.
 * For promotable links, `timingStartedAt` must precede insertion, which can
 * start native loads before control returns to the caller.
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
  const pendingPreloads: Promise<LinkStyleFailure | undefined>[] = [];
  for (let i = 0; i < links.length; i++) {
    // `link.href` is already the absolute, serialized URL that keys the map.
    const speculative = speculativeStylesheetPreloads?.get(links[i].href);
    if (!speculative) continue;
    speculative.claimed = true;
    preloads.push(speculative);
    pendingPreloads.push(speculative.ready);
    timingStartedAt = Math.min(timingStartedAt, speculative.startedAt);
    if (!speculative.settled) preloadsSettled = false;
    else if (speculative.failure) preloadFailed = true;
  }

  const records = componentLinkRecordsFor(root.ownerDocument, links);
  let share = true;
  for (let i = 0; i < records.length; i++) {
    if (records[i].used) continue;
    records[i].used = true;
    records[i].firstUseStartedAt = timingStartedAt;
    share = false;
  }
  if ((flags & COMPONENT_LINKS_EAGER) !== 0) share = true;

  const releasePreloads = (): void => {
    for (let i = 0; i < preloads.length; i++) {
      releaseStylesheetPreload(preloads[i].link);
    }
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
    for (let i = 0; i < links.length; i++) {
      removeLinkListener(links[i], listeners[i]);
    }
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
    guard.release();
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
      // Still hidden by the guard, so switching to the shared sheet is
      // never visible. Author code may have adopted sheets meanwhile, so
      // the list is read and preserved.
      if (share) shareLoadedLinks(root, links, records, flags & ~COMPONENT_ROOT_FRESH);
    }
    reveal();
  };
  const finish = (): void => {
    if (cancelled || remaining !== 0) return;
    if (pendingPreloads.length === 0) {
      complete(false);
      return;
    }
    void Promise.all(pendingPreloads).then(results => {
      complete(results.some(result => result !== undefined));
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
  if (remaining === 0 && pendingPreloads.length === 0) {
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
  bindings: readonly ElementBinding[],
  deferredCallbacks?: DeferredContentCallbacks,
): boolean {
  if (!shadowRoot) return false;
  const root = shadowRoot;

  const links = collectStylesheetLinks(stagingRoot);
  if (links.length === 0) return false;
  activeStyleMounts.get(root)?.();
  const state = getTemplateLinkStyleState(meta);
  let nativeOnly =
    hasBoundStylesheetLink(links, bindings) ||
    hasEventStylesheetLink(meta, state.descriptors);
  if (
    !nativeOnly &&
    state.sheets &&
    !deferredCallbacks?.hasAuthorHydrationLifecycle &&
    !hasAuthorStyle(root, stagingRoot)
  ) {
    if (state.sheets.length === links.length && adoptPreparedSheets(root, state.sheets)) {
      deactivatePromotedLinks(links);
      return false;
    }
    nativeOnly = true;
  }

  const settled = new Uint8Array(links.length);
  const listeners = new Array<EventListener>(links.length);
  const mountStartedAt = performanceNow();
  const timingStartedAt = state.preloadStartedAt === undefined
    ? mountStartedAt
    : Math.min(state.preloadStartedAt, mountStartedAt);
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

  const settle = (index: number): void => {
    if (cancelled || failed || settled[index] !== 0) return;
    settled[index] = 1;
    remaining -= 1;
    removeLinkListeners(index);
    if (remaining === 0) finishMount(true);
  };

  const fail = (index: number): void => {
    if (cancelled || failed) return;
    failed = true;
    nativeOnly = true;
    removeAllLinkListeners();
    removeStylesheetPreloads(state);
    const result =
      state.descriptors.length === links.length
        ? state.results?.[index]
        : undefined;
    finishMount(false, reportStylesheetFailure(host, result?.href || links[index].href, result?.reason));
  };

  const tryAdoptNativeSheets = (): void => {
    if (cancelled || nativeOnly) return;
    if (state.descriptors.length !== links.length) {
      nativeOnly = true;
      return;
    }

    let sheets = state.sheets;
    if (!sheets) {
      sheets = constructNativeStylesheets(
        links,
        state.descriptors,
        timingStartedAt,
      );
      if (!sheets) {
        nativeOnly = true;
        return;
      }
      state.sheets = sheets;
    }

    if (!adoptPreparedSheets(root, sheets)) {
      nativeOnly = true;
      return;
    }

    deactivatePromotedLinks(links);
  };

  function removeLinkListeners(index: number): void {
    removeLinkListener(links[index], listeners[index]);
  }

  function removeAllLinkListeners(): void {
    for (let i = 0; i < links.length; i++) removeLinkListeners(i);
  }

  function armLink(index: number): void {
    listeners[index] = addLinkListener(links[index], index, settle, fail);
  }

  function rearmChangedLinks(previousKeys: readonly string[]): boolean {
    let rearmed = false;
    for (let i = 0; i < links.length; i++) {
      if (previousKeys[i] === nativeLoadKey(links[i])) continue;
      removeLinkListeners(i);
      if (!requiresNativeLoad(links[i])) {
        settled[i] = 1;
        continue;
      }
      settled[i] = 0;
      remaining += 1;
      armLink(i);
      rearmed = true;
    }
    return rearmed;
  }

  function clearActiveMount(): void {
    if (activeStyleMounts.get(root) === cancel) {
      activeStyleMounts.delete(root);
    }
  }

  function appendDeferredContent(): boolean {
    if (!deferContent || contentAppended) return false;
    contentAppended = true;
    while (stagingRoot.firstChild) {
      root.appendChild(stagingRoot.firstChild);
    }
    return true;
  }

  function finishMount(reconcileLinks: boolean, failure?: Error): void {
    const finish = (): void => {
      if (failure) deferredCallbacks?.failed?.(failure);
      commitMount(reconcileLinks);
    };
    if (deferredCallbacks?.run) {
      deferredCallbacks.run(finish);
    } else {
      finish();
    }
  }

  function commitMount(reconcileLinks: boolean): void {
    if (deferContent && !contentAppended) {
      const loadKeys = reconcileLinks ? captureNativeLoadKeys(links) : undefined;
      deferredCallbacks?.beforeAppend?.();
      if (loadKeys && rearmChangedLinks(loadKeys)) return;
    }
    const appended = appendDeferredContent();
    if (appended) {
      try {
        deferredCallbacks?.afterAppend?.();
      } finally {
        finishStyleMount();
      }
    } else {
      finishStyleMount();
    }
  }

  function finishStyleMount(): void {
    const hasAuthoredStyle =
      !nativeOnly && hasAuthorStyle(root, stagingRoot, guardStyle);
    releaseGuard?.();
    releaseGuard = undefined;
    removeStylesheetPreloads(state);
    clearActiveMount();
    if (
      !nativeOnly &&
      !hasAuthoredStyle &&
      state.descriptors.length === links.length
    ) {
      tryAdoptNativeSheets();
    }
    deferredCallbacks?.settled?.();
  }

  const cancel = (discardRoot = false): void => {
    if (cancelled) return;
    cancelled = true;
    removeAllLinkListeners();
    releaseGuard?.();
    releaseGuard = undefined;
    removeStylesheetPreloads(state);
    if (discardRoot) root.replaceChildren();
    clearActiveMount();
    if (!discardRoot) deferredCallbacks?.settled?.();
  };
  activeStyleMounts.set(root, cancel);

  const guard = installGuard(host, root);
  guardStyle = guard.style;
  releaseGuard = guard.release;
  deferContent = !guard.effective;
  deferredCallbacks?.guarded?.();
  for (let i = 0; i < links.length; i++) {
    if (settled[i] !== 0) continue;
    armLink(i);
  }

  if (deferContent) {
    for (let i = 0; i < links.length; i++) root.appendChild(links[i]);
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
    const value = cssText.slice(token.valueStart, token.valueEnd);
    if (value.length > 0 && value.charCodeAt(0) !== 35) {
      let resolved: string;
      try {
        resolved = new URL(value, stylesheetHref).href;
      } catch {
        return undefined;
      }
      output += cssText.slice(copiedThrough, token.valueStart);
      output += token.quoted
        ? escapeCssString(resolved, token.quote)
        : `"${escapeCssString(resolved, 34)}"`;
      copiedThrough = token.valueEnd;
    }
    i = token.closeIndex;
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
    descriptors,
    ready: READY,
  };
  templateLinkStyles.set(meta, state);
  if (descriptors.length === 0) return state;

  if (!supportsConstructableStylesheets()) {
    state.results = fallbackResults(descriptors, 'Constructable stylesheets are unavailable');
    return state;
  }

  const pending = new Array<Promise<LinkStyleFailure | undefined>>(descriptors.length);
  for (let i = 0; i < descriptors.length; i++) {
    pending[i] = warmStylesheet(descriptors[i], state, priority);
  }
  state.ready = Promise.all(pending).then(results => {
    state.results = results;
  });
  return state;
}

function supportsConstructableStylesheets(): boolean {
  return (
    typeof CSSStyleSheet === 'function' &&
    typeof ShadowRoot === 'function' &&
    'adoptedStyleSheets' in ShadowRoot.prototype &&
    typeof CSSStyleSheet.prototype.replaceSync === 'function' &&
    typeof document === 'object' &&
    document.head !== null
  );
}

/** Sample the clock used to correlate native stylesheet requests with their mount. */
export function performanceNow(): number {
  return typeof performance === 'object' && typeof performance.now === 'function'
    ? performance.now()
    : Number.POSITIVE_INFINITY;
}

function removeStylesheetPreloads(state: TemplateLinkStyleState): void {
  const preloads = state.preloads;
  if (!preloads) return;
  state.preloads = undefined;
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
    if (speculative && !speculative.claimed) {
      releaseStylesheetPreload(speculative.link);
    }
    return Promise.resolve({ href, reason: fallbackReason });
  }

  if (speculative && hasDefaultPreloadAttributes(descriptor)) {
    speculative.claimed = true;
    trackStylesheetPreload(state, speculative.link, speculative.startedAt);
    return speculative.ready;
  }
  if (speculative && !speculative.claimed) {
    releaseStylesheetPreload(speculative.link);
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
  if (descriptor?.crossOrigin !== null && descriptor?.crossOrigin !== undefined) {
    preload.crossOrigin = descriptor.crossOrigin;
  }
  if (descriptor?.integrity) preload.integrity = descriptor.integrity;
  if (descriptor?.referrerPolicy) {
    preload.referrerPolicy = descriptor.referrerPolicy;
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
      resolve(reason ? { href, reason } : undefined);
    };
    const timeout = setTimeout(() => {
      finish(`preparation timed out after ${STYLESHEET_PREPARATION_TIMEOUT_MS}ms`);
    }, STYLESHEET_PREPARATION_TIMEOUT_MS);
    preload.onload = () => finish();
    preload.onerror = () => finish('stylesheet preload failed');
    try {
      document.head.appendChild(preload);
    } catch (error) {
      finish(errorMessage(error));
    }
  });
}

function trackStylesheetPreload(
  state: TemplateLinkStyleState,
  preload: HTMLLinkElement,
  startedAt: number,
): void {
  (state.preloads ??= []).push(preload);
  state.preloadStartedAt = state.preloadStartedAt === undefined
    ? startedAt
    : Math.min(state.preloadStartedAt, startedAt);
}

function releaseStylesheetPreload(preload: HTMLLinkElement): void {
  const speculative = speculativeStylesheetPreloads?.get(preload.href);
  if (speculative?.link === preload) {
    if (speculative.cleanupTimer !== undefined) {
      clearTimeout(speculative.cleanupTimer);
    }
    speculativeStylesheetPreloads?.delete(preload.href);
  }
  preload.remove();
}

function hasDocumentStylesheetPreload(href: string): boolean {
  const head = document.head;
  if (typeof head.querySelectorAll !== 'function') return false;
  const candidates = head.querySelectorAll<HTMLLinkElement>(
    'link[rel="preload"][as="style"]',
  );
  for (let i = 0; i < candidates.length; i++) {
    if (resolveHref(candidates[i].href) === href) return true;
  }
  return false;
}

function hasDefaultPreloadAttributes(
  descriptor: TemplateStylesheetDescriptor,
): boolean {
  return (
    descriptor.crossOrigin === null &&
    descriptor.integrity.length === 0 &&
    descriptor.referrerPolicy.length === 0
  );
}

function fallbackResults(
  descriptors: readonly TemplateStylesheetDescriptor[],
  reason: string,
): readonly LinkStyleFailure[] {
  const results = new Array<LinkStyleFailure>(descriptors.length);
  for (let i = 0; i < descriptors.length; i++) {
    results[i] = {
      href: resolveHref(descriptors[i].href),
      reason,
    };
  }
  return results;
}

function unsupportedLinkReason(
  descriptor: TemplateStylesheetDescriptor,
): string | undefined {
  const { disabled, title, hasUnsupportedAttributes, hasInlineStyles, type, referrerPolicy } = descriptor;
  if (hasInlineStyles) {
    return 'mixed inline and external shadow styles require native link cascade order';
  }
  const cause = disabled ? 'disabled stylesheets require'
    : title ? 'titled stylesheets require'
    : hasUnsupportedAttributes ? 'unsupported link attributes require'
    : type && type.toLowerCase() !== 'text/css' ? `stylesheet type "${type}" requires`
    : referrerPolicy && !isReferrerPolicy(referrerPolicy) ? 'unsupported referrer policy requires'
    : undefined;
  return cause && `${cause} native link loading`;
}

function resolveHref(href: string, base: string = document.baseURI): string {
  try {
    return new URL(href, base).href;
  } catch {
    return href;
  }
}

function collectStylesheetLinks(root: ParentNode): HTMLLinkElement[] {
  const candidates = root.querySelectorAll<HTMLLinkElement>('link[rel]');
  const links: HTMLLinkElement[] = [];
  for (let i = 0; i < candidates.length; i++) {
    const link = candidates[i];
    if (isStylesheetLink(link)) links.push(link);
  }
  return links;
}

export function listenLink(
  link: HTMLLinkElement,
  listener: EventListener,
  remove = false,
): void {
  const method = remove ? 'removeEventListener' : 'addEventListener';
  link[method]('load', listener);
  link[method]('error', listener);
}

function addLinkListener(
  link: HTMLLinkElement,
  index: number,
  onLoad: (index: number) => void,
  onError: (index: number) => void,
): EventListener {
  const listener: EventListener = event => {
    if (event.type === 'load') onLoad(index);
    else onError(index);
  };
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

function captureNativeLoadKeys(
  links: readonly HTMLLinkElement[],
): readonly string[] {
  const keys = new Array<string>(links.length);
  for (let i = 0; i < links.length; i++) keys[i] = nativeLoadKey(links[i]);
  return keys;
}

function nativeLoadKey(link: HTMLLinkElement): string {
  return [
    link.disabled ? '1' : '0',
    link.rel,
    link.href,
    link.type,
    link.crossOrigin ?? '',
    link.integrity,
    link.referrerPolicy,
  ].join('\0');
}

function deactivatePromotedLinks(links: readonly HTMLLinkElement[]): void {
  for (let i = 0; i < links.length; i++) links[i].disabled = true;
}

function hasBoundStylesheetLink(
  links: readonly HTMLLinkElement[],
  bindings: readonly ElementBinding[],
): boolean {
  for (let i = 0; i < bindings.length; i++) {
    const element = bindings[i].element;
    for (let linkIndex = 0; linkIndex < links.length; linkIndex++) {
      if (element === links[linkIndex]) return true;
    }
  }
  return false;
}

function hasEventStylesheetLink(
  meta: TemplateMeta,
  descriptors: readonly TemplateStylesheetDescriptor[],
): boolean {
  const groups = meta.eg;
  if (!groups) return false;
  for (let groupIndex = 0; groupIndex < groups.length; groupIndex++) {
    const eventBindings = groups[groupIndex][1];
    for (let bindingIndex = 0; bindingIndex < eventBindings.length; bindingIndex++) {
      const target = eventBindings[bindingIndex][2];
      for (let descriptorIndex = 0; descriptorIndex < descriptors.length; descriptorIndex++) {
        if (descriptors[descriptorIndex].elementIndex === target) return true;
      }
    }
  }
  return false;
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
    const sheet = constructReadableSheet(link, descriptors[i].media);
    if (!sheet) return undefined;
    sheets[i] = sheet;
  }
  return sheets;
}

function hasLoadedSheets(links: readonly HTMLLinkElement[]): boolean {
  for (let i = 0; i < links.length; i++) {
    if (requiresNativeLoad(links[i]) && !links[i].sheet) return false;
  }
  return true;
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
        authorized: false,
        firstUseStartedAt: Number.POSITIVE_INFINITY,
        unpromotable: false,
        used: false,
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
    if (!record.authorized && !record.unpromotable) {
      record.authorized = hasUnredirectedNativeTiming(
        links[i],
        Math.min(timingStartedAt, record.firstUseStartedAt),
      );
      // Later links reuse the same cached response, so they cannot pass either.
      if (!record.authorized) record.unpromotable = true;
    }
    if (
      record.authorized &&
      !record.unpromotable &&
      !record.sheet &&
      !record.source?.deref()?.sheet &&
      links[i].sheet
    ) {
      record.source = new WeakRef(links[i]);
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
      record.sheet ??
      (links[i].sheet ? promoteLink(record, links[i]) : promoteSource(record));
    if (!sheet) return false;
    sheets[i] = sheet;
  }
  if (!adoptPreparedSheets(root, sheets, flags)) return false;
  deactivatePromotedLinks(links);
  return true;
}

function promoteSource(record: ComponentLinkRecord): CSSStyleSheet | undefined {
  const source = record.source?.deref();
  if (!source?.sheet) {
    // Collected, removed, or disabled since it loaded; a later load can
    // replace it.
    record.source = undefined;
    return undefined;
  }
  return promoteLink(record, source);
}

/** Construct the shared sheet from an authorized link's native CSSOM. */
function promoteLink(
  record: ComponentLinkRecord,
  link: HTMLLinkElement,
): CSSStyleSheet | undefined {
  if (record.sheet) return record.sheet;
  if (!record.authorized || record.unpromotable) return undefined;
  const sheet = constructReadableSheet(link);
  record.source = undefined;
  if (!sheet) {
    // Imports, unreadable rules, and unrewritable URLs do not change for the
    // same response, so later roots skip the CSSOM read.
    record.unpromotable = true;
    return undefined;
  }
  record.sheet = sheet;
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
  if (
    typeof performance !== 'object' ||
    typeof performance.getEntriesByName !== 'function'
  ) {
    return false;
  }

  const entries = performance.getEntriesByName(link.href, 'resource');
  for (let i = entries.length - 1; i >= 0; i--) {
    const entry = entries[i] as PerformanceResourceTiming;
    if (
      entry.initiatorType !== 'link' ||
      entry.startTime + 1 < mountStartedAt
    ) {
      continue;
    }
    if (entry.redirectStart !== 0 || entry.redirectEnd !== 0) return false;
    if (entry.workerStart !== 0) return false;
    const status = (entry as PerformanceResourceTiming & {
      readonly responseStatus?: number;
    }).responseStatus;
    if (typeof status === 'number' && status !== 0) {
      return status >= 200 && status < 300;
    }
    return (
      entry.transferSize > 0 ||
      entry.encodedBodySize > 0 ||
      entry.decodedBodySize > 0
    );
  }
  return false;
}

function hasAdoptedSheetsInOrder(
  current: readonly CSSStyleSheet[],
  sheets: readonly CSSStyleSheet[],
  append: boolean,
): boolean {
  const curLen = current.length;
  const sheetLen = sheets.length;
  const start = append ? curLen - sheetLen : 0;
  if (start < 0) return false;
  for (let i = 0; i < sheetLen; i++) {
    if (current[start + i] !== sheets[i]) return false;
  }
  const otherEnd = append ? start : curLen;
  for (let i = append ? 0 : sheetLen; i < otherEnd; i++) {
    if (sheets.includes(current[i])) return false;
  }
  return true;
}

function adoptPreparedSheets(
  root: ShadowRoot,
  sheets: CSSStyleSheet[],
  flags = 0,
): boolean {
  if (!('adoptedStyleSheets' in root)) return false;
  const current = (flags & COMPONENT_ROOT_FRESH) !== 0 ? undefined : root.adoptedStyleSheets;
  let next = sheets;
  if (current?.length) {
    const append = (flags & COMPONENT_LINKS_APPEND) !== 0;
    if (hasAdoptedSheetsInOrder(current, sheets, append)) return true;
    const kept = current.filter(sheet => !sheets.includes(sheet));
    next = append ? [...kept, ...sheets] : [...sheets, ...kept];
  }
  try {
    root.adoptedStyleSheets = next;
    return true;
  } catch {
    return false;
  }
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
    effective,
    release: () => {
      style.remove();
      releaseInlineGuard?.();
    },
    style,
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
  if (cssText.indexOf('\\') !== -1) return true;
  for (
    let open = cssText.indexOf('(');
    open !== -1;
    open = cssText.indexOf('(', open + 1)
  ) {
    if (
      endsWithCssName(cssText, open, 'url') ||
      endsWithCssName(cssText, open, 'image-set')
    ) {
      return true;
    }
  }
  return false;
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
  for (let i = start; i < cssText.length - 1; i++) {
    if (cssText.charCodeAt(i) === 42 && cssText.charCodeAt(i + 1) === 47) {
      return i + 1;
    }
  }
  return cssText.length;
}

interface UrlToken {
  readonly closeIndex: number;
  readonly quote: number;
  readonly quoted: boolean;
  readonly valueEnd: number;
  readonly valueStart: number;
}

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
    return {
      closeIndex: cursor,
      quote,
      quoted: true,
      valueEnd,
      valueStart,
    };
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
  while (
    valueEnd > valueStart &&
    isCssWhitespace(cssText.charCodeAt(valueEnd - 1))
  ) {
    valueEnd -= 1;
  }
  return {
    closeIndex: cursor,
    quote: 0,
    quoted: false,
    valueEnd,
    valueStart,
  };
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
  let escaped = '';
  let copiedThrough = 0;
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code !== quote && code !== 92) continue;
    escaped += value.slice(copiedThrough, i);
    escaped += code === 92 ? '\\\\' : `\\${String.fromCharCode(code)}`;
    copiedThrough = i + 1;
  }
  return copiedThrough === 0
    ? value
    : escaped + value.slice(copiedThrough);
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
  return (
    value === 'no-referrer' ||
    value === 'no-referrer-when-downgrade' ||
    value === 'origin' ||
    value === 'origin-when-cross-origin' ||
    value === 'same-origin' ||
    value === 'strict-origin' ||
    value === 'strict-origin-when-cross-origin' ||
    value === 'unsafe-url'
  );
}

function reportStylesheetFailure(
  host: HTMLElement,
  href: string,
  reason?: string,
): Error {
  const message = `[WebUI] Stylesheet "${href}" failed to load for <${host.localName}>.`;
  console.error(
    `${message}${reason ? ` Constructable preparation failed: ${reason}.` : ''} ` +
    'The component will continue with its native stylesheet links and may be unstyled.',
  );
  return new Error(`${message} Check the stylesheet URL and its network or CSP failure.`);
}

function ignorePromiseResults(): void {}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
