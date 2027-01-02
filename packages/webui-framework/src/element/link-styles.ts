// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  adoptPreparedSheets,
  COMPONENT_LINKS_EAGER,
  COMPONENT_LINKS_NO_SHARE,
  COMPONENT_ROOT_FRESH,
  listenLink,
  performanceNow,
  supportsConstructableStylesheets,
} from './sheet-adopt.js';
export {
  adoptPreparedSheets,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_LINKS_STRICT,
  COMPONENT_ROOT_FRESH,
  listenLink,
  performanceNow,
  supportsConstructableStylesheets,
} from './sheet-adopt.js';
import {
  finishRenderWork,
  invokeRenderCallback,
  MOUNT_WORK,
  queueRenderWork,
  renderWork,
} from '../render-completion-contract.js';
import type { AotHost, AotListener, AotView } from './aot-types.js';
import {
  getTemplateStylesheets,
  isAsciiWhitespace,
  isStylesheetRelation,
  matchesAsciiLower,
  templateHasMarkup,
  templateHtmlMayContainLink,
  templateHtmlMayContainStyles,
  type TemplateStylesheetDescriptor,
} from '../template-content.js';
import type { TemplateBlockMeta, TemplateMeta } from '../template-types.js';
import type { ComponentStyles } from './styles.js';
import {
  appendLinkResource,
  awaitPreloadLink,
  collectRootLinkHrefs,
  collectStyleLinkHrefs,
  createNonced,
} from './style-common.js';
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
  r: Promise<LinkStyleFailure | undefined>;
  /** Whether `r` has settled. */
  s: boolean;
  readonly t: number;
}

interface InstalledGuard {
  readonly e: boolean;
  readonly r: () => void;
  readonly s: HTMLStyleElement;
}

export type DeferredContentCallbacks = readonly [
  guarded?: () => void,
  settled?: () => void,
  run?: (append: () => void) => void,
  failed?: (error: Error) => void,
  onAdopted?: (reconcile: () => boolean) => void,
  beforeAppend?: () => void,
  afterAppend?: () => void,
];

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

/**
 * Prepare known resources without importing or mounting a component/template body.
 *
 * `priority: 'low'` prepares them speculatively (see `preloadComponentAssetStyles`).
 */
export function prepareComponentStyleRoots(
  roots: readonly string[],
  priority?: RequestPriority,
): Promise<void> | undefined {
  const hrefs = collectRootLinkHrefs(roots);
  return hrefs && preloadComponentAssetStyles(hrefs, priority);
}
const NO_LINK_STYLE_STATE: TemplateLinkStyleState = {
  d: [],
  ready: READY,
};
const CSS_IMPORT_RULE = 3;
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
const activeComponentGuards = new WeakMap<HTMLElement, Set<ComponentGuardCancel>>();
const linkReconcilers = new WeakMap<HTMLElement, () => boolean>();
let anyLinkReconciler = false;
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
  for (const meta of Object.values(templates)) {
    const ready = prepareTemplateLinkStyles(meta);
    if (ready) (pending ??= []).push(ready);
  }
  return pending && Promise.all(pending).then(() => {});
}

/** Prepare every Link-mode component stylesheet in a registered catalog. */
export function prepareComponentStyleLinks(
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  const hrefs = collectStyleLinkHrefs(styles, resident);
  return hrefs && preloadComponentAssetStyles(hrefs);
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
  if (
    !hrefs.length
    || !supportsConstructableStylesheets()
    || (priority === 'low' && waitForLoad(() => { void preloadComponentAssetStyles(hrefs, priority); }))
  ) return;

  const preloads = speculativeStylesheetPreloads ??= new Map();
  const headHrefs = [...(document.head.querySelectorAll?.<HTMLLinkElement>('link[rel="preload"][as="style"]') ?? [])]
    .map(l => resolveHref(l.href));
  let pending: Promise<LinkStyleFailure | undefined>[] | undefined;
  for (const raw of hrefs) {
    if (!raw) continue;
    const href = resolveAsset(raw), existing = preloads.get(href);
    if (existing) { (pending ??= []).push(existing.r); continue; }
    if (headHrefs.includes(href)) continue;

    const link = createStylesheetPreload(href, undefined, priority);
    const preload: SpeculativeStylesheetPreload = {
      c: false,
      l: link,
      t: performanceNow(),
      r: undefined as unknown as Promise<LinkStyleFailure | undefined>,
      s: false,
    };
    preload.r = awaitPreloadLink(link, r => {
      preload.s = true;
      return (preload.f = r ? { href, r } : undefined);
    });
    preloads.set(href, preload);
    (pending ??= []).push(preload.r);
    preload.tm = setTimeout(releaseStylesheetPreload, SPECULATIVE_PRELOAD_TTL_MS, link);
  }
  return pending && Promise.all(pending).then(() => {});
}

/** Return an already-promoted or promotable shared sheet for one component link resource or URL. */
export function promotedComponentLinkSheet(
  owner: Document,
  resource: string | { href: string; base?: string },
): CSSStyleSheet | undefined {
  const href = typeof resource === 'string' ? resource : resolveAsset(resource.href, owner, resource);
  const record = componentLinkRecords.get(owner)?.get(href);
  return record && (record.sh ?? promoteLink(record));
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

/** Append a native-only component link when promotion was already ruled out. */
export function tryAppendNativeComponentLink(
  target: ShadowRoot,
  id: string,
  resource: { href: string; base?: string },
): HTMLLinkElement | null | false {
  const owner = target.ownerDocument, href = resolveAsset(resource.href, owner, resource);
  const record = componentLinkRecords.get(owner)?.get(href);
  if (!record?.m || !record.u) return false;
  const link = appendLinkResource(owner, target, id, href, null);
  return link.href === href && link.sheet && !speculativeStylesheetPreloads?.has(href) ? null : link;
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
  if (!links.length || !supportsConstructableStylesheets()) return;

  const preloads: SpeculativeStylesheetPreload[] = [];
  for (const link of links) {
    const sp = speculativeStylesheetPreloads?.get(link.href);
    if (!sp) continue;
    sp.c = true;
    preloads.push(sp);
    if (sp.t < timingStartedAt) timingStartedAt = sp.t;
  }

  const records = links.map(l => componentLinkRecordFor(root.ownerDocument, l.href));
  let share = true;
  for (const r of records) {
    if (r.m) continue;
    r.m = true;
    if (timingStartedAt < r.t) r.t = timingStartedAt;
    share = false;
  }
  share = !(flags & COMPONENT_LINKS_NO_SHARE) && (share || !!(flags & COMPONENT_LINKS_EAGER));

  const releasePreloads = (): void => {
    for (const preload of preloads) releaseStylesheetPreload(preload.l);
  };

  // Memory-cached links expose their native sheets on insertion. Settle them
  // before the template is wired: nothing paints in between, so no guard or
  // load wait is needed, and later mounts in this pass can share the result.
  const prevAdopted = root.adoptedStyleSheets?.length;
  if (preloads.every(p => p.s) && links.every(link => !requiresNativeLoad(link) || !!link.sheet)) {
    if (!preloads.some(p => p.f)) {
      authorizeLoadedLinks(links, records, timingStartedAt);
      if (share) shareLoadedLinks(root, links, records, flags, prevAdopted);
    }
    releasePreloads();
    return;
  }

  const guard = installGuard(host, root);
  const listeners = new Array<EventListener | undefined>(links.length);
  let remaining = 0, cancelled = false, tracked = false;

  const reveal = (error?: Error, aborted?: boolean): void => {
    if (cancelled) return;
    cancelled = true;
    unlistenLinks(links, listeners);
    releasePreloads();
    const notify = tracked && !aborted;
    const set = notify ? activeComponentGuards.get(host) : undefined;
    const state = set?.delete(cancel) && !set.size ? (activeComponentGuards.delete(host), 2) : 1;
    guard.r();
    if (notify) onLinkGuard?.(host, state, error);
  };
  const cancel = (): void => { reveal(undefined, true); };
  const fail = (i: number): void => { reveal(reportStylesheetFailure(host, links[i].href)); };
  const complete = (errored?: boolean): void => {
    if (cancelled) return;
    if (!errored) {
      authorizeLoadedLinks(links, records, timingStartedAt);
      if (share) shareLoadedLinks(root, links, records, flags & ~COMPONENT_ROOT_FRESH, prevAdopted);
    }
    reveal();
  };
  const finish = (): void => {
    if (cancelled || remaining) return;
    if (preloads.length) void Promise.all(preloads.map(p => p.r)).then(r => complete(r.some(Boolean)));
    else complete();
  };
  const settle = (): void => { if (!cancelled && !--remaining) finish(); };

  remaining = watchLinkList(links, listeners, true, settle, fail);
  if (!remaining && !preloads.length) return finish();
  tracked = true;
  let set = activeComponentGuards.get(host);
  if (!set) { activeComponentGuards.set(host, set = new Set()); onLinkGuard?.(host, 0); }
  set.add(cancel);
  if (!remaining) finish();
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

/** Run any retained warm Shadow `<link>` reconciler after a host's lifecycle hooks finish. */
export function reconcileTemplateLinkStyles(host: HTMLElement): void {
  if (!anyLinkReconciler) return;
  const fn = linkReconcilers.get(host);
  if (fn?.()) linkReconcilers.delete(host);
}

/** AOT adapter for `installTemplateLinkStyles` — collects view listener targets and wires render-work hooks. */
export function installAotTemplateLinkStyles(
  host: HTMLElement & AotHost,
  meta: TemplateMeta,
  staging: DocumentFragment | Element,
  view: AotView,
  hasHook: boolean,
  onCommit: () => void,
): boolean {
  const ls = view.ls;
  const targets = ls ? view.t.concat((Array.isArray(ls) ? ls : [ls]).map(l => l?.t as Node)) : view.t;
  const hs = host as unknown as { $r?: AotView | null; $h?: boolean };
  const doneWork = (): void => { finishRenderWork(host, MOUNT_WORK); };
  return installTemplateLinkStyles(host, meta, host.shadowRoot, staging, targets, [
    () => { queueRenderWork(host, MOUNT_WORK); },
    doneWork,
    (append) => invokeRenderCallback(host, () => {
      try { host.$b(append); } catch (e) { doneWork(); throw e; }
    }),
    (e) => { renderWork?.x(host, e); },
    hasHook ? (fn) => { anyLinkReconciler = true; linkReconcilers.set(host, fn); } : undefined,
    () => { if (hs.$r === view && hs.$h) view.up(host, view, void 0, void 0, false, true); },
    onCommit,
  ]);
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
  cbs?: DeferredContentCallbacks,
): boolean {
  if (!shadowRoot) return false;
  const links = [...stagingRoot.querySelectorAll<HTMLLinkElement>('link[rel]')].filter(isStylesheetLink);
  if (!links.length) return false;
  activeStyleMounts.get(shadowRoot)?.();
  const state = getTemplateLinkStyleState(meta);
  let nativeOnly = targets.some(node => links.includes(node as HTMLLinkElement));
  const loadKey = (l: HTMLLinkElement): string =>
    [+l.disabled, l.rel, l.href, l.media, l.type, l.crossOrigin, l.integrity, l.referrerPolicy].join('\0');
  const sheets = state.sh;
  if (!nativeOnly && sheets && !hasAuthorStyle(shadowRoot, stagingRoot)) {
    if (sheets.length === links.length && adoptPreparedSheets(shadowRoot, sheets)) {
      deactivatePromotedLinks(links);
      if (cbs?.[4]) {
        const snap = links.map(loadKey);
        cbs[4](() => {
          const adopted = shadowRoot.adoptedStyleSheets, live = links.filter(l => l.parentNode === shadowRoot);
          if (
            !shadowRoot.querySelector('style')
            && sheets.every(s => adopted.includes(s))
            && live.length === links.length
            && live.every((l, i) => loadKey(l) === snap[i])
          ) return false;
          shadowRoot.adoptedStyleSheets = adopted.filter(s => !sheets.includes(s));
          deactivatePromotedLinks(live, false);
          installComponentLinkStyles(host, shadowRoot, live, COMPONENT_LINKS_NO_SHARE);
          return true;
        });
      }
      return false;
    }
    nativeOnly = true;
  }

  if (!links.some(requiresNativeLoad)) return false;
  const listeners = new Array<EventListener | undefined>(links.length);
  const mountStartedAt = performanceNow();
  let remaining = 0, failed = false, cancelled = false, contentAppended = false, deferContent = false;
  let guard: InstalledGuard | undefined;

  const done = (): void => {
    guard?.r();
    guard = undefined;
    removeStylesheetPreloads(state);
    if (activeStyleMounts.get(shadowRoot) === cancel) activeStyleMounts.delete(shadowRoot);
  };

  const settle = (): void => { if (!cancelled && !failed && !--remaining) finishMount(true); };

  const fail = (i: number): void => {
    if (cancelled || failed) return;
    failed = nativeOnly = true;
    unlistenLinks(links, listeners);
    const result = state.d.length === links.length ? state.res?.[i] : undefined;
    finishMount(false, reportStylesheetFailure(host, result?.href || links[i].href, result?.r));
  };

  function finishMount(reconcileLinks: boolean, failure?: Error): void {
    const finish = (): void => {
      if (failure) cbs?.[3]?.(failure);
      if (deferContent && !contentAppended) {
        const loadKeys = reconcileLinks ? links.map(loadKey) : undefined;
        cbs?.[5]?.();
        if (loadKeys) {
          for (let i = 0; i < links.length; i++) {
            const l = links[i];
            if (loadKeys[i] === loadKey(l)) continue;
            listenLink(l, listeners[i], true);
            listeners[i] = undefined;
            if (!requiresNativeLoad(l)) continue;
            remaining++;
            addLinkListener(l, i, listeners, settle, fail);
          }
          if (remaining) return;
        }
        contentAppended = true;
        while (stagingRoot.firstChild) shadowRoot!.appendChild(stagingRoot.firstChild);
        try { cbs?.[6]?.(); } finally { finishStyleMount(); }
        return;
      }
      finishStyleMount();
    };
    cbs?.[2] ? cbs[2](finish) : finish();
  }

  function finishStyleMount(): void {
    const authored = !nativeOnly && hasAuthorStyle(shadowRoot!, stagingRoot, guard?.s);
    done();
    if (!cancelled && !nativeOnly && !authored && state.d.length === links.length) {
      const sheets = state.sh ?? constructNativeStylesheets(links, state.d, mountStartedAt);
      if (sheets && adoptPreparedSheets(shadowRoot!, (state.sh = sheets))) deactivatePromotedLinks(links);
      else nativeOnly = true;
    }
    cbs?.[1]?.();
  }

  const cancel = (discardRoot = false): void => {
    if (cancelled) return;
    cancelled = true;
    unlistenLinks(links, listeners);
    if (discardRoot) shadowRoot.replaceChildren();
    done();
    if (!discardRoot) cbs?.[1]?.();
  };
  activeStyleMounts.set(shadowRoot, cancel);

  guard = installGuard(host, shadowRoot);
  deferContent = !guard.e;
  cbs?.[0]?.();
  remaining = watchLinkList(links, listeners, false, settle, fail);
  if (deferContent) for (const link of links) shadowRoot.appendChild(link);
  return deferContent;
}

/** Cancel pending Link-mode guards and mounts before a host is destroyed. */
export function cancelTemplateLinkStyleMount(
  root: ShadowRoot | null,
  host?: HTMLElement,
): boolean {
  if (host) {
    if (anyLinkReconciler) linkReconcilers.delete(host);
    const set = activeComponentGuards.get(host);
    if (set) { activeComponentGuards.delete(host); for (const fn of set) fn(); }
  }
  const cancel = root && activeStyleMounts.get(root);
  return !!cancel && (cancel(true), true);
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
  if (!/\\|(?:url|image-set)\(/i.test(cssText)) return cssText;
  const ch = (k: number): number => cssText.charCodeAt(k);
  const isQ = (c: number): boolean => c === 34 || c === 39;
  const fn = (k: number, n: string): boolean => ch(k + n.length) === 40 && matchesAsciiLower(cssText, k, n);
  const len = cssText.length;
  let quote = 0, output = '', copiedThrough = 0;
  for (let i = 0; i < len; i++) {
    const code = ch(i);
    if (quote) {
      if (code === 92) i++;
      else if (code === quote) quote = 0;
      continue;
    }
    if (isQ(code)) { quote = code; continue; }
    if (code === 47 && ch(i + 1) === 42) {
      const end = cssText.indexOf('*/', i + 2);
      i = end < 0 ? len : end + 1;
      continue;
    }
    if (code === 92) return;
    const prev = i ? ch(i - 1) : 0, lo = prev | 32;
    if (prev >= 128 || prev === 45 || prev === 95 || (prev >= 48 && prev <= 57) || (lo >= 97 && lo <= 122)) continue;
    if (fn(i, 'image-set') || fn(i, '-webkit-image-set')) return;
    if (!fn(i, 'url')) continue;

    let cur = i + 4;
    while (isAsciiWhitespace(ch(cur))) cur++;
    const q = ch(cur), quoted = isQ(q);
    const valueStart = quoted ? ++cur : cur;
    while (cur < len) {
      const c = ch(cur);
      if (c === 92) return;
      if (quoted ? c === q : c === 41) break;
      if (!quoted && (isQ(c) || c === 40 || (c === 47 && ch(cur + 1) === 42))) return;
      cur++;
    }
    if (cur >= len) return;
    let valueEnd = cur;
    if (quoted) {
      cur++;
      while (isAsciiWhitespace(ch(cur))) cur++;
      if (ch(cur) !== 41) return;
    } else {
      while (valueEnd > valueStart && isAsciiWhitespace(ch(valueEnd - 1))) valueEnd--;
    }
    const value = cssText.slice(valueStart, valueEnd);
    if (value && value.charCodeAt(0) !== 35) {
      let resolved: string;
      try { resolved = new URL(value, stylesheetHref).href; } catch { return; }
      output += cssText.slice(copiedThrough, valueStart);
      const escaped = resolved.replace(quoted && q === 39 ? /[\\']/g : /[\\"]/g, '\\$&');
      output += quoted ? escaped : `"${escaped}"`;
      copiedThrough = valueEnd;
    }
    i = cur;
  }
  return copiedThrough ? output + cssText.slice(copiedThrough) : cssText;
}

function getTemplateLinkStyleState(
  meta: TemplateBlockMeta,
  priority?: RequestPriority,
): TemplateLinkStyleState {
  let state = templateLinkStyles.get(meta);
  if (state) return state;
  const d = templateHtmlMayContainLink(meta.h) ? getTemplateStylesheets(meta) : undefined;
  templateLinkStyles.set(meta, state = d ? { d, ready: READY } : NO_LINK_STYLE_STATE);
  if (!d?.length) return state;
  if (!supportsConstructableStylesheets()) {
    const r = typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'constructable stylesheets unavailable' : 'native';
    state.res = d.map(x => ({ href: resolveHref(x.href), r }));
  } else {
    state.ready = Promise.all(d.map(x => warmStylesheet(x, state!, priority))).then(r => { state!.res = r; });
  }
  return state;
}

function removeStylesheetPreloads(state: TemplateLinkStyleState): void {
  const preloads = state.p;
  if (!preloads) return;
  state.p = undefined;
  void state.ready.then(() => preloads.forEach(releaseStylesheetPreload));
}

function warmStylesheet(
  d: TemplateStylesheetDescriptor,
  state: TemplateLinkStyleState,
  priority?: RequestPriority,
): Promise<LinkStyleFailure | undefined> {
  const href = resolveHref(d.href), r = unsupportedLinkReason(d), sp = speculativeStylesheetPreloads?.get(href);
  const track = (l: HTMLLinkElement, t: number): void => {
    (state.p ??= []).push(l);
    const rec = componentLinkRecordFor(document, l.href);
    if (t < rec.t) rec.t = t;
  };
  if (!r && sp && d.co === null && !d.int && !d.rp) return (sp.c = true, track(sp.l, sp.t), sp.r);
  if (sp && !sp.c) releaseStylesheetPreload(sp.l);
  if (r) return Promise.resolve({ href, r });
  const l = createStylesheetPreload(href, d, priority);
  track(l, performanceNow());
  return awaitPreloadLink(l, f => (f ? { href, r: f } : undefined));
}

function createStylesheetPreload(
  href: string,
  descriptor?: TemplateStylesheetDescriptor,
  priority?: RequestPriority,
): HTMLLinkElement {
  const l = createNonced(document, 'link');
  l.rel = 'preload';
  l.as = 'style';
  l.href = href;
  if (priority === 'low') l.fetchPriority = priority;
  if (descriptor) {
    const { co, int, rp } = descriptor;
    if (co != null) l.crossOrigin = co;
    if (int) l.integrity = int;
    if (rp) l.referrerPolicy = rp;
  }
  return l;
}

function releaseStylesheetPreload(preload: HTMLLinkElement): void {
  const sp = speculativeStylesheetPreloads?.get(preload.href);
  if (sp?.l === preload) {
    clearTimeout(sp.tm);
    speculativeStylesheetPreloads!.delete(preload.href);
  }
  preload.remove();
}

function unsupportedLinkReason(
  descriptor: TemplateStylesheetDescriptor,
): string | undefined {
  const { dis, ttl, uns, inl, typ, rp } = descriptor;
  const badRp = !!rp && !/^(no-referrer(-when-downgrade)?|(strict-)?origin(-when-cross-origin)?|same-origin|unsafe-url)$/.test(rp);
  const badTyp = !!typ && typ.toLowerCase() !== 'text/css';
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    const cause = inl ? 'mixed inline/external'
      : dis ? 'disabled'
      : ttl ? 'titled'
      : uns ? 'unsupported attributes'
      : badTyp ? `type "${typ}"`
      : badRp ? 'unsupported referrerPolicy'
      : undefined;
    return cause && `${cause} requires native link`;
  }
  return inl || dis || ttl || uns || badTyp || badRp ? 'native' : undefined;
}

function resolveHref(href: string): string {
  try {
    return new URL(href, document.baseURI).href;
  } catch {
    return href;
  }
}

function watchLinkList(
  links: readonly HTMLLinkElement[],
  listeners: (EventListener | undefined)[],
  skipLoaded: boolean,
  onLoad: (index: number) => void,
  onError: (index: number) => void,
): number {
  let n = 0;
  for (let i = 0; i < links.length; i++) {
    if (requiresNativeLoad(links[i]) && !(skipLoaded && links[i].sheet)) {
      n++;
      addLinkListener(links[i], i, listeners, onLoad, onError);
    }
  }
  return n;
}

function addLinkListener(
  link: HTMLLinkElement,
  index: number,
  listeners: (EventListener | undefined)[],
  onLoad: (index: number) => void,
  onError: (index: number) => void,
): void {
  const listener: EventListener = event => {
    if (listeners[index] !== listener) return;
    listenLink(link, listener, true);
    listeners[index] = undefined;
    (event.type === 'load' ? onLoad : onError)(index);
  };
  listeners[index] = listener;
  listenLink(link, listener);
}

function unlistenLinks(links: readonly HTMLLinkElement[], listeners: (EventListener | undefined)[]): void {
  for (let i = 0; i < links.length; i++) {
    listenLink(links[i], listeners[i], true);
    listeners[i] = undefined;
  }
}

function requiresNativeLoad(link: HTMLLinkElement): boolean {
  const type = isStylesheetLink(link) && !link.disabled ? link.type.toLowerCase() : null;
  return type === '' || type === 'text/css';
}

function isStylesheetLink(link: HTMLLinkElement): boolean {
  return isStylesheetRelation(link) && link.hasAttribute('href');
}

function deactivatePromotedLinks(links: readonly HTMLLinkElement[], disabled = true): void {
  for (const link of links) link.disabled = disabled;
}

function constructNativeStylesheets(
  links: readonly HTMLLinkElement[],
  descriptors: readonly TemplateStylesheetDescriptor[],
  mountStartedAt: number,
): CSSStyleSheet[] | undefined {
  const owner = links[0].ownerDocument;
  const sheets = new Array<CSSStyleSheet>(links.length);
  for (let i = 0; i < links.length; i++) {
    const link = links[i], d = descriptors[i];
    if (unsupportedLinkReason(d)) return;
    const record = componentLinkRecordFor(owner, link.href);
    if (mountStartedAt < record.t) record.t = mountStartedAt;
    if (!hasUnredirectedNativeTiming(link, record.t) || !(sheets[i] = constructReadableSheet(link, d.med)!)) return;
  }
  return sheets;
}

function componentLinkRecordFor(owner: Document, href: string): ComponentLinkRecord {
  let records = componentLinkRecords.get(owner);
  if (!records) componentLinkRecords.set(owner, records = new Map());
  let record = records.get(href);
  if (!record) records.set(href, record = { a: false, t: Infinity, u: false, m: false });
  return record;
}

/** Record which loaded links prove their Document's response is promotable. */
function authorizeLoadedLinks(
  links: readonly HTMLLinkElement[],
  records: readonly ComponentLinkRecord[],
  t: number,
): void {
  for (let i = 0; i < links.length; i++) {
    const r = records[i], l = links[i];
    if (!r.a && !r.u && !(r.a = hasUnredirectedNativeTiming(l, t < r.t ? t : r.t))) r.u = true;
    if (r.a && !r.u && !r.sh && !r.src?.deref()?.sheet && l.sheet) r.src = new WeakRef(l);
  }
}

/** Adopt the shared sheets for loaded links, promoting each URL at most once. */
function shareLoadedLinks(
  root: ShadowRoot,
  links: readonly HTMLLinkElement[],
  records: readonly ComponentLinkRecord[],
  flags: number,
  prev: number | undefined,
): boolean {
  if (root.adoptedStyleSheets?.length !== prev) return false;
  for (let el = links[0].nextElementSibling; el; el = el.nextElementSibling) {
    if (
      el.getAttribute('data-webui-resource')
        ? !links.includes(el as HTMLLinkElement)
        : el.localName === 'webui-route' && el.querySelector?.('[data-webui-resource]')
    ) {
      return false;
    }
  }
  const sheets = new Array<CSSStyleSheet>(links.length);
  for (let i = 0; i < links.length; i++) {
    const l = links[i], p = l.parentNode;
    if ((p !== undefined && p !== root) || !(sheets[i] = records[i].sh ?? promoteLink(records[i], l.sheet ? l : undefined)!)) {
      return false;
    }
  }
  if (!adoptPreparedSheets(root, sheets, flags)) return false;
  deactivatePromotedLinks(links);
  return true;
}

/** Construct the shared sheet from an authorized link's native CSSOM. */
function promoteLink(
  record: ComponentLinkRecord,
  link: HTMLLinkElement | undefined = record.src?.deref(),
): CSSStyleSheet | undefined {
  if (record.sh || !record.a || record.u) return record.sh;
  record.src = undefined;
  return link?.sheet ? (record.sh = constructReadableSheet(link)) ?? void (record.u = true) : undefined;
}

/** Build a sheet from a native load already authorized by the caller. */
function constructReadableSheet(link: HTMLLinkElement, media?: string): CSSStyleSheet | undefined {
  let rules: CSSRuleList;
  try { rules = link.sheet!.cssRules; } catch { return; }
  const rewritten = new Array<string>(rules.length);
  for (let i = 0; i < rules.length; i++) {
    const rule = rules[i];
    if (rule.type === CSS_IMPORT_RULE) return;
    const cssText = rewriteCssUrls(rule.cssText, link.href);
    if (cssText === undefined) return;
    rewritten[i] = cssText;
  }
  try {
    const sheet = new CSSStyleSheet(media ? { baseURL: link.href, media } : { baseURL: link.href });
    sheet.replaceSync(rewritten.join('\n'));
    return sheet;
  } catch {}
}

function hasUnredirectedNativeTiming(
  link: HTMLLinkElement,
  mountStartedAt: number,
): boolean {
  const entries = performance?.getEntriesByName?.(link.href, 'resource');
  if (!entries) return false;
  for (let i = entries.length - 1; i >= 0; i--) {
    const e = entries[i] as PerformanceResourceTiming & { readonly responseStatus?: number };
    if (e.initiatorType !== 'link' || e.startTime + 1 < mountStartedAt) continue;
    return !(e.redirectStart || e.redirectEnd || e.workerStart) && (
      e.responseStatus
        ? e.responseStatus >= 200 && e.responseStatus < 300
        : !!(e.transferSize || e.encodedBodySize || e.decodedBodySize)
    );
  }
  return false;
}

function hasAuthorStyle(
  root: ShadowRoot,
  stagingRoot: ParentNode,
  guard?: HTMLStyleElement,
): boolean {
  return !!(stagingRoot.querySelector('style') || [...root.querySelectorAll('style')].some(el => el !== guard));
}

function installGuard(host: HTMLElement, root: ShadowRoot): InstalledGuard {
  const s = createNonced(document, 'style');
  s.textContent = GUARD_CSS;
  root.prepend(s);
  let e = false, rel: (() => void) | undefined;
  try { e = !!s.sheet?.cssRules.length; } catch {}
  if (!e) {
    const hs = host.style, had = host.hasAttribute('style'), imp = 'important';
    const g = (p: string, v: string) => {
      const ov = hs.getPropertyValue(p), op = hs.getPropertyPriority(p);
      hs.setProperty(p, v, imp);
      return () => {
        if (hs.getPropertyValue(p) === v && hs.getPropertyPriority(p) === imp) {
          ov ? hs.setProperty(p, ov, op) : hs.removeProperty(p);
        }
      };
    };
    const a = g('transition-property', 'none'), b = g('visibility', 'hidden');
    rel = () => { b(); a(); if (!had && !host.getAttribute('style')) host.removeAttribute('style'); };
  }
  return { e, s, r: () => { s.remove(); rel?.(); } };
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
