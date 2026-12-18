// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * CSS Modules (`--css module`) component stylesheet strategy.
 *
 * Uses Import Maps and `import(specifier, { with: { type: 'css' } })` with
 * zero dependency on Link promotion (`link-styles.ts`) or inline `<style>`
 * harvesting (`inline-styles.ts`).
 */

import {
  adoptPreparedSheets,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_STRICT,
} from './sheet-adopt.js';
import { setImportMapContent } from '../trusted-types-policy.js';
import {
  catalogFor,
  fail,
  type DocumentCatalog,
} from './style-catalog.js';
import {
  createNonced,
  hasCompactId,
  insertMarker,
  markClosureComplete,
  markResourceInstalled,
  markerScope,
  owningDocument,
  styleGlobal,
  type StyleTarget,
  type TargetStyleState,
} from './style-common.js';
import { enableModuleStyleEngine } from './styles.js';

declare const __WEBUI_DEV__: boolean;

export type CssModule = { default: CSSStyleSheet };
export type CssModuleLoader = (specifier: string) => Promise<CssModule>;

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

export function loadModule(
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

function commitModules(
  target: StyleTarget,
  ids: readonly string[],
  sheets: readonly CSSStyleSheet[],
  styleState: TargetStyleState,
): void {
  const state = styleState.mo!;
  const ordered: CSSStyleSheet[] = [];
  for (const [id, current] of state) {
    const idx = ids.indexOf(id);
    const sheet = idx >= 0 && idx < sheets.length ? sheets[idx] : current;
    if (sheet && !ordered.includes(sheet)) ordered.push(sheet);
  }
  if (
    ordered.length &&
    !adoptPreparedSheets(target, ordered, COMPONENT_LINKS_APPEND | COMPONENT_LINKS_STRICT)
  ) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'Failed to adopt component module stylesheets.'
        : 'Invalid styles.',
    );
  }
  const catalog = catalogFor(owningDocument(target));
  const markers = styleState.me;
  for (let i = 0; i < sheets.length; i++) {
    const id = ids[i];
    if (!state.has(id)) continue;
    state.set(id, sheets[i]);
    markResourceInstalled(styleState, id, catalog.resources.get(id));
    // Drop the element reference with the node so an adopted fallback does not
    // stay reachable for the lifetime of the CSS tree.
    const marker = markers?.get(id);
    if (marker) {
      marker.remove();
      markers?.delete(id);
    }
  }
  if (markers?.size === 0) styleState.me = undefined;
}

export async function finishModuleLoads(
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

export function installModuleClosure(
  target: StyleTarget,
  catalog: DocumentCatalog,
  closure: readonly string[],
  rootId: string | undefined,
  state: TargetStyleState,
): Promise<void> | undefined {
  const ids: string[] = [];
  const loads: Promise<CSSStyleSheet>[] = [];
  const add = (id: string): void => {
    if (hasCompactId(state.i, id) || ids.includes(id)) return;
    const r = catalog.resources.get(id);
    if (r?.kind === 'module') {
      (state.mo ??= new Map()).has(id) || state.mo.set(id, undefined);
      ids.push(id);
      loads.push(loadModule(target, r));
    }
  };
  state.me?.forEach((_, id) => add(id));
  for (let i = 0; i < closure.length; i++) add(closure[i]);
  return ids.length ? finishModuleLoads(target, rootId, ids, loads, state) : undefined;
}

/** Insert a Module resource as an ordered DOM `<style>` node in mixed CSS trees. */
function appendModuleElement(
  target: StyleTarget,
  _catalog: DocumentCatalog,
  id: string,
  resource: { css: string },
  before: Element | null,
  staged: boolean,
): Element | undefined {
  if (staged) return undefined;
  const el = createNonced(owningDocument(target), 'style');
  el.textContent = resource.css;
  return insertMarker(markerScope(target), el, id, 'module', before);
}

/** Install only the CSS Modules (`--css module`) component stylesheet engine. */
export function installModuleStylesRuntime(): void {
  enableModuleStyleEngine([installModuleClosure, appendModuleElement]);
}
