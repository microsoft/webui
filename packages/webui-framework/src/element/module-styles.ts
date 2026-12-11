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
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_APPEND,
  COMPONENT_LINKS_STRICT,
  COMPONENT_ROOT_FRESH,
} from './sheet-adopt.js';
import { setImportMapContent } from '../trusted-types-policy.js';
import {
  catalogFor,
  fail,
  registerComponentStyleCatalog,
  type DocumentCatalog,
} from './style-catalog.js';
import {
  createNonced,
  markClosureComplete,
  markResourceInstalled,
  owningDocument,
  styleGlobal,
  type StyleTarget,
  type TargetStyleState,
} from './style-common.js';
import { installComponentStyleRuntime, type ComponentStyleRuntime } from './style-runtime.js';
import { installConfiguredMountedStyles, setActiveStyleOps } from './styles.js';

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
    fail('Failed to adopt component module stylesheets.');
  }
  const catalog = catalogFor(owningDocument(target));
  const markers = styleState.me;
  for (let i = 0; i < sheets.length; i++) {
    const id = ids[i];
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
  modules: ReadonlySet<string>,
  rootId: string | undefined,
  state: TargetStyleState,
): Promise<void> {
  const order = state.mo ??= new Map();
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
  return finishModuleLoads(target, rootId, ids, loads, state);
}

const moduleStyleRuntime: ComponentStyleRuntime = {
  install: (tag, target, host, freshShadow, meta) => installConfiguredMountedStyles(
    tag,
    target,
    host,
    (meta.lp ? COMPONENT_LAZY_OWNER : 0) | (freshShadow ? COMPONENT_ROOT_FRESH : 0),
  ),
};

function registerModuleStyles(value: unknown): undefined {
  registerComponentStyleCatalog(value);
  return undefined;
}

/** Install only the CSS Modules (`--css module`) component stylesheet engine. */
export function installModuleStylesRuntime(): void {
  setActiveStyleOps(false, undefined, undefined, installModuleClosure);
  installComponentStyleRuntime(moduleStyleRuntime);
  if (typeof window !== 'undefined' && typeof window.addEventListener === 'function') {
    window.__webuiRegisterComponentStyles = registerModuleStyles;
  }
}
