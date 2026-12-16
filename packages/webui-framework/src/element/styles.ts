// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared component stylesheet closure engine.
 *
 * Strictly decoupled from individual CSS strategy implementations (`link`,
 * `light-link`, `style`, `module`) so each strategy installer pulls ONLY its
 * own engine while multiple strategies still compose additively when needed.
 */

import {
  adoptPreparedSheets,
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_EAGER,
  COMPONENT_LINKS_NO_SHARE,
  COMPONENT_ROOT_FRESH,
  listenLink,
  performanceNow,
} from './sheet-adopt.js';
import type {
  installComponentLinkStyles,
  templateMayContainAuthorStyles,
} from './link-styles.js';
import {
  catalogFor,
  ensureStyleCatalogBridge,
  fail,
  registerComponentStyleCatalog,
  type ComponentStyleResource,
  type ComponentStyles,
  type DocumentCatalog,
} from './style-catalog.js';
import { installedStyleCaps, noteStyleCap } from './style-catalog-contract.js';
import {
  claimSsrComponentStyles,
  directResourceMarkers,
  dropCompactId,
  hasCompactId,
  installOrderedElements,
  isDocument,
  markClosureComplete,
  markResourceInstalled,
  owningDocument,
  targetStates,
  targetStyleState,
  type demoteAdoptedSheets,
  type enableLinkCommon,
  type ResourceAppender,
  type StyleTarget,
  type TargetStyleState,
} from './style-common.js';
import type {
  appendStyleResource,
  InlineStyleResource,
  promoteInlineStyle,
} from './inline-styles.js';
import type { installModuleClosure } from './module-styles.js';
import {
  installComponentStyleRuntime,
  type ComponentStyleRuntime,
  type LazyLinkWaiter,
} from './style-runtime.js';

declare const __WEBUI_DEV__: boolean;

export { isComponentStyleMarker, isComponentStyleResourceMarker } from './style-markers.js';
export {
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_EAGER,
  COMPONENT_ROOT_FRESH,
} from './sheet-adopt.js';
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
export { documentLinks, enableLazyComponentStyles } from './style-common.js';

/** Internal compact tuple handlers so bundlers mangle all references without string keys. */
export type ShadowLinkOps = readonly [
  tryAppendNative: (
    target: ShadowRoot,
    id: string,
    resource: { href: string; base?: string },
  ) => HTMLLinkElement | null | false,
  promotedSheet: (owner: Document, resource: { href: string; base?: string }) => CSSStyleSheet | undefined,
  install: typeof installComponentLinkStyles,
];
export type InlineStyleOps = readonly [
  append: typeof appendStyleResource,
  promote: typeof promoteInlineStyle,
  demote: typeof demoteAdoptedSheets,
];
export type ModuleStyleOps = readonly [
  install: typeof installModuleClosure,
  prepareOrdered: (
    target: StyleTarget,
    catalog: DocumentCatalog,
    closure: readonly string[],
    state: TargetStyleState,
    fallback: ResourceAppender,
    end: number,
  ) => readonly [readonly string[], ResourceAppender] | undefined,
  demote: typeof demoteAdoptedSheets,
];

let opLink: ReturnType<typeof enableLinkCommon> | undefined;
let opShadow: ShadowLinkOps | undefined;
let opStyle: InlineStyleOps | undefined;
let opMod: ModuleStyleOps | undefined;
let checkAuthorStyles: typeof templateMayContainAuthorStyles | undefined;
let prepareLinkStyles: ((
  styles: ComponentStyles,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
) => Promise<void> | undefined) | undefined;

const sharedStyleRuntime: ComponentStyleRuntime = {
  install: (tag, target, host, freshShadow, meta) => installMountedComponentStyles(
    tag,
    target,
    host,
    (meta.lp ? COMPONENT_LAZY_OWNER : 0)
      | (freshShadow ? COMPONENT_ROOT_FRESH : 0)
      | ((opShadow || opStyle) && (!freshShadow || checkAuthorStyles?.(meta)) ? COMPONENT_LINKS_EAGER : 0),
  ),
  lz: (rootId, target, host, waitLinks) => installStyles(rootId, target, host, 0, false, waitLinks),
};

function registerStyleBridge(
  value: unknown,
  resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
): Promise<void> | undefined {
  const styles = registerComponentStyleCatalog(value);
  return prepareLinkStyles?.(styles, resident);
}

/** Ensure the shared component style runtime and global registration bridge are active. */
export function activateSharedStyleRuntime(): ComponentStyleRuntime {
  ensureStyleCatalogBridge();
  installComponentStyleRuntime(sharedStyleRuntime);
  if (
    typeof window < 'u' &&
    typeof window.addEventListener === 'function' &&
    window.__webuiRegisterComponentStyles !== registerStyleBridge
  ) {
    window.__webuiRegisterComponentStyles = registerStyleBridge;
    if (window.__webui?.componentStyles) {
      registerComponentStyleCatalog(window.__webui.componentStyles);
    }
  }
  return sharedStyleRuntime;
}

/** Additively enable Light or Shadow+Light Link stylesheet handling. */
export function enableLinkStyleEngine(
  appendLink: ReturnType<typeof enableLinkCommon>,
  prepareLinks: NonNullable<typeof prepareLinkStyles>,
  shadowOps?: ShadowLinkOps,
  checkAuthor?: typeof templateMayContainAuthorStyles,
): ComponentStyleRuntime {
  opLink = appendLink;
  noteStyleCap(shadowOps ? 3 : 1);
  if (shadowOps) opShadow = shadowOps;
  if (checkAuthor) checkAuthorStyles = checkAuthor;
  // Shadow Link preloader takes precedence if both light and shadow are composed.
  if (shadowOps || !prepareLinkStyles) prepareLinkStyles = prepareLinks;
  return activateSharedStyleRuntime();
}

/** Additively enable inline `<style>` harvesting and shared-sheet promotion. */
export function enableInlineStyleEngine(ops: InlineStyleOps): ComponentStyleRuntime {
  opStyle = ops;
  noteStyleCap(4);
  return activateSharedStyleRuntime();
}

/** Additively enable CSS Modules (`--css module`) import-map loading and adoption. */
export function enableModuleStyleEngine(ops: ModuleStyleOps): ComponentStyleRuntime {
  opMod = ops;
  noteStyleCap(8);
  return activateSharedStyleRuntime();
}

function appendResource(
  target: StyleTarget,
  catalog: DocumentCatalog,
  id: string,
  resource: ComponentStyleResource,
  before: Element | null = null,
  staged = false,
): Element | undefined {
  return opLink && resource.kind === 'link'
    ? opLink(target, id, resource, before, staged)
    : opStyle && resource.kind === 'style' && !staged
      ? opStyle[0](target, catalog, id, resource, before)
      : undefined;
}

/**
 * Adopt shared sheets for every Link or inline Style resource a ShadowRoot
 * closure still needs.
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

function finalizeLazyStyles(
  rootId: string,
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  host: HTMLElement,
  waitLinks: LazyLinkWaiter,
  linkElements: HTMLLinkElement[] | undefined,
  lazyFlags: number,
  ready?: Promise<void>,
): Promise<void> | undefined {
  let markers: Map<string, Element> | undefined;
  let links: HTMLLinkElement[] | undefined;
  let idByLink: Map<HTMLLinkElement, string> | undefined;
  for (const id of closure) {
    if (catalog.resources.get(id)?.kind !== 'link') continue;
    const link = (markers ??= directResourceMarkers(target, state, catalog))
      ?.get(id) as HTMLLinkElement | undefined;
    if (!link || link.disabled || link.sheet) continue;
    (links ??= []).push(link);
    (idByLink ??= new Map()).set(link, id);
  }
  const done = (): void => {
    if (!isDocument(target) && linkElements?.length) {
      opShadow?.[2](host, target, linkElements, COMPONENT_LINKS_EAGER | COMPONENT_LINKS_APPEND | lazyFlags);
    }
    if (!ready) markClosureComplete(state, rootId);
  };
  const p = links
    ? waitLinks(links, (link) => {
      link.remove();
      const index = state.dl?.byId;
      if (index) for (const [key, element] of index) if (element === link) index.delete(key);
      state.m = state.c = undefined;
      const id = idByLink!.get(link)!;
      const drop = (x: string): void => { state.i = dropCompactId(state.i, x); };
      drop(id);
      catalog.resources.get(id)?.members?.forEach(drop);
    }, done)
    : (done(), undefined);
  return ready ? Promise.all([ready, p]).then(() => { markClosureComplete(state, rootId); }) : p;
}

function defaultWaitLazyLinks(
  links: readonly HTMLLinkElement[],
  onError: (link: HTMLLinkElement) => void,
  done: () => void,
): Promise<void> {
  return Promise.all(links.map(link => new Promise<void>((resolve, reject) => {
    const settled: EventListener = event => {
      listenLink(link, settled, true);
      if (event.type === 'load') return resolve();
      onError(link);
      reject(new Error(`[WebUI] Stylesheet failed to load: ${link.href}`));
    };
    listenLink(link, settled);
  }))).then(done);
}

/** Install one root's ordered style closure into a Document or ShadowRoot. */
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
  return installStyles(rootId, target, host, 0, false, defaultWaitLazyLinks);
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
  if (opStyle && resource.kind === 'style') {
    const sheet = opStyle[1](catalog, id, resource, target.ownerDocument, flags);
    if (!sheet || !adoptPreparedSheets(target, [sheet], flags)) {
      appendResource(target, catalog, id, resource);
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

function installStyles(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement | undefined,
  flags: number,
  mounting = false,
  waitLinks?: LazyLinkWaiter,
): Promise<void> | undefined {
  const catalog = catalogFor(owningDocument(target));
  const closure = catalog.closures.get(rootId);
  const isShadow = !isDocument(target);
  if (mounting && host && (flags & COMPONENT_ROOT_FRESH) !== 0 &&
      closure?.length === 1 && isShadow &&
      target.firstChild === null && host.parentElement?.localName !== 'webui-route' &&
      !targetStates.has(target)) {
    const id = closure[0];
    const resource = catalog.resources.get(id);
    if (resource && tryInstallFreshStyle(rootId, id, target, host, resource, flags, catalog)) {
      return undefined;
    }
  }
  const singleShadow = mounting && closure?.length === 1 && closure[0] === rootId &&
    isShadow && typeof targetStates.get(target) !== 'object';
  const claimed = mounting && host && catalog.resources.size !== 0
    ? claimSsrComponentStyles(host, target, catalog, flags)
    : undefined;
  // An empty own closure can still need SSR Module resources from its CSS tree.
  if (!closure || (mounting && closure.length === 0 && catalog.resources.size === 0)) return undefined;
  const state = claimed ?? targetStyleState(target, catalog);
  // Match the fresh-root representation after claiming one complete SSR
  // resource. Module markers and previously active roots retain their state.
  if (singleShadow && state.i === rootId && !state.me) {
    targetStates.set(target, rootId);
    return undefined;
  }
  if (hasCompactId(state.c, rootId)) {
    state.dl?.record(host, closure);
    return undefined;
  }

  let lastNonMod = -1;
  let noShare = 0;
  let nonLink = 0;
  let hasElementWork = false;
  let miss = state.me?.size && !opMod ? 3 : -1;
  for (let i = closure.length; i--; ) {
    const id = closure[i];
    const installed = hasCompactId(state.i, id);
    const r = catalog.resources.get(id);
    if (!r) {
      if (installed) continue;
      fail(
        typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? `Missing component style resource "${id}" for closure "${rootId}".`
          : 'Missing.',
      );
    }
    const k = r.kind;
    if (k !== 'module' && lastNonMod < 0) lastNonMod = i;
    if (k === 'link') { if (nonLink) noShare = COMPONENT_LINKS_NO_SHARE; }
    else nonLink = 1;
    if (!installed) {
      const c = 'l_sm'.indexOf(k[0]) || (isShadow ? 1 : 0);
      if (miss < 0 && !(installedStyleCaps & (1 << c))) miss = c;
      if (lastNonMod >= 0) hasElementWork = true;
    }
  }
  if (miss >= 0) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      const [fn, sub] = [['lightLinkStyles', 'light-link'], ['linkStyles', 'link'], ['inlineStyles', 'style'], ['moduleStyles', 'module']][miss];
      fail(`Pass { styles } to startRuntime() before mounting styled <${rootId}> (import { ${fn} } from '@microsoft/webui-framework/styles/${sub}.js').`);
    }
    fail('Missing.');
  }

  const ord = opMod?.[1](target, catalog, closure, state, appendResource, lastNonMod);

  let linkElements: HTMLLinkElement[] | undefined;
  if (hasElementWork || ord) {
    const markers = waitLinks
      ? undefined
      : directResourceMarkers(target, state, catalog);
    const isShadowMount = !waitLinks && host !== undefined && isShadow;
    const adopted =
      isShadowMount &&
      !ord &&
      markers === undefined &&
      adoptPromotedClosure(target, catalog, closure, state, flags);
    if (!adopted) {
      const fn = ord ? ord[1] : appendResource;
      (opStyle ?? opMod)?.[2](target, catalog, closure, state, lastNonMod, fn, markers, opShadow?.[1]);
      linkElements = [];
      const linkStartedAt = isShadowMount && opShadow ? performanceNow() : 0;
      installOrderedElements(
        target,
        catalog,
        ord ? ord[0] : closure,
        state,
        markers,
        fn,
        rootId,
        linkElements,
      );
      if (isShadowMount) opShadow?.[2](host, target, linkElements, flags | noShare, linkStartedAt);
    }
  }

  state.dl?.record(host, closure);

  const ready = opMod?.[0](target, catalog, closure, lastNonMod, waitLinks ? undefined : rootId, state);
  if (waitLinks) {
    return finalizeLazyStyles(
      rootId, target, catalog, closure, state, host!, waitLinks, linkElements,
      noShare, ready,
    );
  }
  if (!ready) markClosureComplete(state, rootId);
  return ready;
}
