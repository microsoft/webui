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
import { noteStyleCap } from './style-catalog-contract.js';
import {
  claimSsrComponentStyles,
  directResourceMarkers,
  hasCompactId,
  installOrderedElements,
  isDocument,
  markClosureComplete,
  markResourceInstalled,
  owningDocument,
  targetStates,
  targetStyleState,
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
];
export type ModuleStyleOps = readonly [
  install: typeof installModuleClosure,
  prepareOrdered: (
    target: StyleTarget,
    catalog: DocumentCatalog,
    closure: readonly string[],
    state: TargetStyleState,
    fallback: ResourceAppender,
  ) => readonly [readonly string[], ResourceAppender] | undefined,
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
    (meta.lp ? COMPONENT_LAZY_OWNER : 0) | (opShadow || opStyle
      ? (!freshShadow
        ? COMPONENT_LINKS_EAGER
        : checkAuthorStyles?.(meta)
          ? COMPONENT_ROOT_FRESH | COMPONENT_LINKS_EAGER
          : COMPONENT_ROOT_FRESH)
      : (freshShadow ? COMPONENT_ROOT_FRESH : 0)),
  ),
  lz: (rootId, target, host, waitLinks) =>
    installStyles(rootId, target, host, 0, false, (r, t, c, cl, s, h, els) =>
      finalizeLazyStyles(r, t, c, cl, s, h, waitLinks, els)),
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
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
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

/** Validate and publish definitions and ordered closures for one owning Document. */
export function registerComponentStyles(value: unknown, document?: Document): void {
  registerComponentStyleCatalog(value, document);
}

function appendResource(
  target: StyleTarget,
  catalog: DocumentCatalog,
  id: string,
  resource: ComponentStyleResource,
  before: Element | null = null,
  staged = false,
): Element | undefined {
  if (opLink && resource.kind === 'link') {
    return opLink(target, id, resource, before, staged);
  }
  return opStyle && resource.kind === 'style' && !staged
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
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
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
    for (let m = 0; m < members.length; m++) covered.add(members[m]);
  }
  if (!ids || !adoptPreparedSheets(target, sheets!, flags)) return false;
  for (let i = 0; i < ids.length; i++) {
    markResourceInstalled(state, ids[i], catalog.resources.get(ids[i]));
  }
  return true;
}

type LazyStyleFinalizer = (
  rootId: string,
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  host: HTMLElement,
  linkElements?: HTMLLinkElement[],
) => Promise<void> | undefined;

function finalizeLazyStyles(
  rootId: string,
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  host: HTMLElement,
  waitLinks: LazyLinkWaiter,
  linkElements?: HTMLLinkElement[],
): Promise<void> | undefined {
  let markers: Map<string, Element> | undefined;
  let links: HTMLLinkElement[] | undefined;
  let idByLink: Map<HTMLLinkElement, string> | undefined;
  for (const id of closure) {
    const resource = catalog.resources.get(id);
    if (resource?.kind !== 'link') continue;
    const link = (markers ??= directResourceMarkers(target, state, catalog))
      ?.get(id) as HTMLLinkElement | undefined;
    if (!link || link.disabled || link.sheet) continue;
    (links ??= []).push(link);
    (idByLink ??= new Map()).set(link, id);
  }
  const done = (): void => {
    if (!isDocument(target) && linkElements?.length) {
      opShadow?.[2](host, target, linkElements, COMPONENT_LINKS_EAGER | COMPONENT_LINKS_APPEND);
    }
    markClosureComplete(state, rootId);
  };
  if (!links) {
    done();
    return undefined;
  }
  return waitLinks(links, (link) => {
    link.remove();
    const index = state.dl?.byId;
    if (index) for (const [key, element] of index) if (element === link) index.delete(key);
    state.m = state.c = undefined;
    const id = idByLink!.get(link)!;
    const installed = state.i;
    if (typeof installed === 'string') state.i = undefined;
    else if (installed) {
      installed.delete(id);
      catalog.resources.get(id)?.members?.forEach(m => installed.delete(m));
    }
  }, done);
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
  return installStyles(rootId, target, host, 0, false, (r, t, c, cl, s, h, els) =>
    finalizeLazyStyles(r, t, c, cl, s, h, defaultWaitLazyLinks, els));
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
  const singleShadow = mounting && closure?.length === 1 && closure[0] === rootId &&
    !isDocument(target) && typeof targetStates.get(target) !== 'object';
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

  const ord = opMod?.[1](target, catalog, closure, state, appendResource);
  let hasElementWork = false;
  let modules: Set<string> | undefined;
  if (state.me) {
    for (const id of state.me.keys()) {
      if (!hasCompactId(state.i, id)) (modules ??= new Set()).add(id);
    }
  }
  for (let i = 0; i < closure.length; i++) {
    const id = closure[i];
    if (hasCompactId(state.i, id)) continue;
    const resource = catalog.resources.get(id);
    if (!resource) fail(`Missing component style resource "${id}" for closure "${rootId}".`);
    if (resource.kind === 'module' && (!ord || i >= ord[0].length)) (modules ??= new Set()).add(id);
    else hasElementWork = true;
  }

  let linkElements: HTMLLinkElement[] | undefined;
  if (hasElementWork) {
    const markers = onLazy
      ? undefined
      : directResourceMarkers(target, state, catalog);
    const isShadowMount = !onLazy && !ord && host !== undefined && !isDocument(target);
    const adopted =
      isShadowMount &&
      markers === undefined &&
      adoptPromotedClosure(target, catalog, closure, state, flags);
    if (!adopted) {
      linkElements = [];
      const linkStartedAt = isShadowMount && opShadow ? performanceNow() : 0;
      installOrderedElements(
        target,
        catalog,
        ord ? ord[0] : closure,
        state,
        markers,
        ord ? ord[1] : appendResource,
        rootId,
        linkElements,
      );
      if (isShadowMount) opShadow?.[2](host, target, linkElements, flags, linkStartedAt);
    }
  }

  state.dl?.record(host, closure);

  const ready = modules && opMod
    ? opMod[0](target, catalog, modules, onLazy ? undefined : rootId, state)
    : undefined;
  if (onLazy) {
    const finish = (): Promise<void> | undefined => onLazy(rootId, target, catalog, closure, state, host!, linkElements);
    return ready ? ready.then(finish) : finish();
  }
  if (!ready) markClosureComplete(state, rootId);
  return ready;
}
