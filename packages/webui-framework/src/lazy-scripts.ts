// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Custom element scripts of lazy regions.
 *
 * `webui build` emits `lazy.webui.js`, which registers one loader per
 * scripted component a region introduces. Applications import it through
 * their own bundler, so each loader is an ordinary dynamic import that the
 * bundler splits, resolves against its public path, and fingerprints.
 */

import type { TemplateMeta } from './template-types.js';
import { hasPendingTemplateDefinition } from './template-registry.js';
import { afterLoad } from './speculation.js';

// Development tracking is removed from production bundles.
declare const __WEBUI_DEV__: boolean;

/** Loads the module that defines one custom element. */
type LazyScriptLoader = () => Promise<unknown>;

/** Compiler-owned region dependencies, independent of application loading policy. */
type LazyRegions = Readonly<Record<string, readonly string[]>>;
/** Generated imports keyed by custom element tag. */
type LazyScriptLoaders = Readonly<Record<string, LazyScriptLoader>>;

type RegionScripts = readonly [tags: readonly string[], scripts: LazyScriptLoaders];
const loaders = new Map<string, RegionScripts>();
/** Settled successes are removed; transient failures store `[error]` and terminal failures stay as their rejected promise. */
const loads = new Map<string, Promise<void> | [unknown]>();
/** Terminal (non-transient) lazy load failures across packs and scripts. */
export const terminal = new Set<unknown>();
export const noop = (): void => {};
/** Development only: tags a region asked for, and tags already reported. */
let requested: Set<string> | undefined;
let warned: Set<string> | undefined;
let warnedUnscripted = false;

/** Throw a prefixed lazy-runtime error, optionally marking it as terminal. */
export function failLazy(message: string, permanent?: boolean): never {
  const error = new Error(`[WebUI] ${message}`);
  if (permanent) terminal.add(error);
  throw error;
}

/**
 * Detect native ES module `import()` failures whose rejection is cached or
 * permanent for the document lifetime (browser module map rejections and parse
 * errors).
 */
function isNativeImportError(error: unknown): boolean {
  return error instanceof SyntaxError
    || (error instanceof TypeError && error.message.includes('module'));
}

/** Register generated dependencies and their dynamic imports. */
export function addScripts(regions: LazyRegions, scripts: LazyScriptLoaders): void {
  for (const region of Object.keys(regions)) {
    loaders.set(region, [regions[region], scripts]);
  }
  if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
    afterLoad(() => warnStartupDefinitions(hasPendingTemplateDefinition));
  }
}

/** Load a region's custom elements; `undefined` when every one is already available. */
export function loadScripts(region: string): Promise<unknown> | undefined {
  const entry = loaders.get(region);
  if (!entry) return;
  let waits: Promise<unknown>[] | undefined;
  for (const tag of entry[0]) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) (requested ??= new Set()).add(tag);
    let loading = loads.get(tag);
    if (loading === undefined && declared(tag)) continue;
    if (!loading || Array.isArray(loading)) {
      const prev = loading;
      loading = startScript(tag, entry[1][tag]).then(
        () => { loads.delete(tag); },
        (error: unknown) => {
          if (terminal.has(error) || isNativeImportError(error) || (prev && prev[0] === error)) {
            terminal.add(error);
          } else {
            loads.set(tag, [error]);
          }
          throw error;
        },
      );
      loading.catch(noop);
      loads.set(tag, loading);
    }
    (waits ??= []).push(loading);
  }
  return waits && Promise.all(waits);
}

async function startScript(tag: string, loader: LazyScriptLoader | undefined): Promise<void> {
  await loader?.();
  if (!declared(tag)) {
    failLazy(
      `Lazy module did not declare <${tag}>.` +
        (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? ' Rebuild matching lazy.webui.js and component modules.'
          : ''),
      true,
    );
  }
}

function declared(tag: string): boolean {
  return !!customElements.get(tag) || hasPendingTemplateDefinition(tag);
}

/**
 * Development: report lazy-only tags that a static import declared before any
 * region needed them. A WebUI component whose template has not arrived is
 * declared but not yet defined, which `declared` reports.
 */
export function warnStartupDefinitions(declared: (tag: string) => boolean): void {
  for (const [tags] of loaders.values()) {
    for (const tag of tags) {
      if (requested?.has(tag) || warned?.has(tag) || !(customElements.get(tag) || declared(tag))) continue;
      (warned ??= new Set()).add(tag);
      console.warn(
        `[WebUI] <${tag}> is only used inside lazy regions but was defined at startup; remove its static import so it loads with its region.`,
      );
    }
  }
}

/**
 * Development: report once that a pack registered scripted components no
 * loader covers and nothing declared, which renders them as empty elements.
 * It happens when an application omitted its generated installer.
 */
export function warnUnscriptedComponents(
  region: string,
  templates: Readonly<Record<string, TemplateMeta>>,
  declared: (tag: string) => boolean,
): void {
  if (warnedUnscripted) return;
  let missing = '';
  for (const tag of Object.keys(templates)) {
    // Region bodies and shared blocks are hostless, and scriptless components
    // get compiler-owned hosts.
    if (templates[tag].f || templates[tag].th || customElements.get(tag) || declared(tag)) continue;
    let covered = false;
    for (const [tags] of loaders.values()) covered ||= tags.includes(tag);
    if (!covered) missing += `${missing ? ', ' : ''}<${tag}>`;
  }
  if (!missing) return;
  warnedUnscripted = true;
  console.warn(
    `[WebUI] Lazy region "${region}" registered ${missing}, but no script defines them, so they render empty. Import lazy.webui.js before starting the runtime.`,
  );
}
