// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared component stylesheet closure engine.
 *
 * Strategy-specific handlers (Link, inline Style, CSS Module) are wired via
 * internal tuples in {@link setActiveStyleOps} so builds targeting a single CSS
 * strategy tree-shake unused engines completely while keeping zero unmangled
 * property-key overhead in the default multi-strategy bundle.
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
import {
  installComponentLinkStyles,
  isNativeOnlyComponentLink,
  isSettledNativeComponentLink,
  promotedComponentLinkSheet,
} from './link-styles.js';
import { resolveAsset } from '../asset-base.js';
import {
  catalogFor,
  fail,
  registerComponentStyleCatalog,
  setInlineStyleHarvester,
  type ComponentStyleResource,
  type DocumentCatalog,
} from './style-catalog.js';
import {
  appendLinkResource,
  claimSsrComponentStyles,
  directResourceMarkers,
  documentLinks,
  enableLazyComponentStyles,
  hasCompactId,
  installOrderedElements,
  isDocument,
  markClosureComplete,
  markerScope,
  markResourceInstalled,
  owningDocument,
  targetStates,
  targetStyleState,
  type StyleTarget,
  type TargetStyleState,
} from './style-common.js';
import {
  appendStyleResource,
  captureInlineStylesBeforeRemove,
  harvestInlineStyles,
  promoteInlineStyle,
  type InlineStyleResource,
} from './inline-styles.js';
import {
  finishModuleLoads,
  loadModule,
  setCssModuleLoaderForTests,
} from './module-styles.js';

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
export { captureInlineStylesBeforeRemove, harvestInlineStyles } from './inline-styles.js';
export { setCssModuleLoaderForTests } from './module-styles.js';

/** Internal compact tuple handlers so bundlers mangle all references without string keys. */
export type ShadowLinkOps = readonly [
  isNativeOnly: typeof isNativeOnlyComponentLink,
  isSettled: typeof isSettledNativeComponentLink,
  promotedSheet: typeof promotedComponentLinkSheet,
  install: typeof installComponentLinkStyles,
];
export type InlineStyleOps = readonly [
  append: typeof appendStyleResource,
  promote: (
    catalog: DocumentCatalog,
    id: string,
    resource: InlineStyleResource,
    owner: Document,
    flags: number,
  ) => CSSStyleSheet | undefined,
];
export type ModuleStyleOps = readonly [
  load: typeof loadModule,
  finish: typeof finishModuleLoads,
];

let opLink = false;
let opShadow: ShadowLinkOps | undefined;
let opStyle: InlineStyleOps | undefined;
let opMod: ModuleStyleOps | undefined;

/** Register the active strategy handlers for configured runtime mounts. */
export function setActiveStyleOps(
  link: boolean,
  shadowLink?: ShadowLinkOps,
  style?: InlineStyleOps,
  module?: ModuleStyleOps,
): void {
  opLink = link;
  opShadow = shadowLink;
  opStyle = style;
  opMod = module;
}

function ensureDefaultOps(): void {
  if (!opLink && !opShadow && !opStyle && !opMod) {
    setActiveStyleOps(
      true,
      [isNativeOnlyComponentLink, isSettledNativeComponentLink, promotedComponentLinkSheet, installComponentLinkStyles],
      [appendStyleResource, promoteInlineStyle],
      [loadModule, finishModuleLoads],
    );
  }
}

/** Validate and publish definitions and ordered closures for one owning Document. */
export function registerComponentStyles(value: unknown, document?: Document): void {
  setInlineStyleHarvester(harvestInlineStyles);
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
    const document = owningDocument(target);
    return appendLinkResource(document, markerScope(target), id, resolveAsset(resource.href, document, resource), before, staged);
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
      ? opShadow?.[2](owner, resolveAsset(resource.href, owner, resource))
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
        const index = state.dl?.byId;
        if (index) for (const [key, element] of index) if (element === link) index.delete(key);
        state.m = state.c = undefined;
        const installed = state.i;
        if (typeof installed === 'string') state.i = undefined;
        else if (installed) {
          installed.delete(id);
          resource.members?.forEach(m => installed.delete(m));
        }
        reject(new Error(`[WebUI] Stylesheet failed to load: ${link.href}`));
      };
      listenLink(link, settled);
    }));
  }
  const done = (): void => {
    if (!isDocument(target) && linkElements?.length) {
      opShadow?.[3](host, target, linkElements, COMPONENT_LINKS_EAGER | COMPONENT_LINKS_APPEND);
    }
    markClosureComplete(state, rootId);
  };
  return pending ? Promise.all(pending).then(done) : (done(), undefined);
}

/** Install one root's ordered style closure into a Document or ShadowRoot. */
export function installComponentStyles(
  rootId: string,
  target: StyleTarget,
  host?: HTMLElement,
): Promise<void> | undefined {
  ensureDefaultOps();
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
  ensureDefaultOps();
  return installStyles(rootId, target, host, flags, true);
}

/** Configured runtime mount path — uses only the strategies registered via {@link setActiveStyleOps}. */
export function installConfiguredMountedStyles(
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
  ensureDefaultOps();
  return installStyles(rootId, target, host, 0, false, finishLazyStyles);
}

/** Configured lazy mount path — reuses active strategies without pulling in unselected engines. */
export function installConfiguredLazyStyles(
  rootId: string,
  target: StyleTarget,
  host: HTMLElement,
): Promise<void> | undefined {
  return installStyles(rootId, target, host, 0, false, finishLazyStyles);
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
    const owner = target.ownerDocument;
    const href = resolveAsset(resource.href, owner, resource);
    if (!opShadow[0](owner, href)) return false;
    const link = appendLinkResource(owner, target, id, href, null);
    if (!opShadow[1](link, href)) unsettledLink = link;
  } else {
    return false;
  }
  if (rootId === id && !resource.members && !unsettledLink) {
    targetStates.set(target, rootId);
  } else {
    const state: TargetStyleState = {};
    markResourceInstalled(state, id, resource);
    targetStates.set(target, state);
    if (unsettledLink) opShadow?.[3](host, target, [unsettledLink], flags);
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
  if (hasCompactId(state.c, rootId)) {
    state.dl?.record(host, closure);
    return undefined;
  }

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
    if (resource.kind === 'module') (modules ??= new Set()).add(id);
    else hasElementWork = true;
  }

  let linkElements: HTMLLinkElement[] | undefined;
  if (hasElementWork) {
    const markers = onLazy
      ? undefined
      : directResourceMarkers(target, state, catalog);
    const isShadowMount = !onLazy && host !== undefined && !isDocument(target);
    const adopted =
      isShadowMount &&
      markers === undefined &&
      adoptPromotedClosure(target, catalog, closure, state, flags);
    if (!adopted) {
      linkElements = [];
      const linkStartedAt = opShadow ? performanceNow() : 0;
      installOrderedElements(
        target,
        catalog,
        closure,
        state,
        markers,
        appendResource,
        rootId,
        linkElements,
      );
      if (isShadowMount) opShadow?.[3](host, target, linkElements, flags, linkStartedAt);
    }
  }

  state.dl?.record(host, closure);

  let ready: Promise<void> | undefined;
  if (modules && opMod) {
    const order = state.mo ??= new Map();
    const ids: string[] = [];
    const loads: Promise<CSSStyleSheet>[] = [];
    for (const id of modules) {
      const resource = catalog.resources.get(id);
      if (resource?.kind === 'module') {
        if (!order.has(id)) order.set(id, undefined);
        ids.push(id);
        loads.push(opMod[0](target, resource));
      }
    }
    ready = opMod[1](target, onLazy ? undefined : rootId, ids, loads, state);
  }
  if (onLazy) {
    const finish = (): Promise<void> | undefined => onLazy(rootId, target, catalog, closure, state, host!, linkElements);
    return ready ? ready.then(finish) : finish();
  }
  if (!ready) markClosureComplete(state, rootId);
  return ready;
}
