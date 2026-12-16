// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Template registry — stores compiled metadata objects from the Rust compiler.
 *
 * Each entry is a metadata object with:
 * - `h`  — static HTML for the component template
 * - `tx` — text runs `[slot, parts]` for text binding positions
 * - `a`  — attribute binding metadata
 * - `ag` — attribute target groups `[path, startIndex, count]`
 * - `c`  — conditional blocks `[conditionRef, blockIndex, slot]`
 * - `r`  — repeat/for blocks `[collection, itemVar, blockIndex, slot, keyPath?]`
 * - `eg` — grouped element events `[eventName, [[handlerName, argSpecs, targetIndex, usesEvent?]]]`
 * - `b`  — nested compiled block metadata
 * - `sd` — shadow DOM flag for client-created components
 * - `re` — root events on the host element
 * - `tr` — state roots referenced by the compiled template
 * - `ta` — observed host attributes index-aligned with `tr`
 * - `th` — compiler-owned dormant TemplateElement host flag
 *
 * Template registration notifies optional runtimes so dynamically loaded route
 * templates can be claimed without coupling the router to the framework.
 */

export type {
  CompiledAttrGroupMeta,
  CompiledAttrMeta,
  CompiledAttrPart,
  CompiledCondition,
  CompiledConditionFn,
  CompiledConditionalMeta,
  CompiledDepEntry,
  CompiledDepMap,
  CompiledEventArg,
  CompiledEventArgs,
  CompiledEventBindingMeta,
  CompiledEventGroupMeta,
  PathRef,
  PathSpec,
  CompiledTextRunMeta,
  TemplateBlockMeta,
  TemplateBlockReference,
  TemplateMeta,
  TemplateNodeIndex,
  TemplateSlot,
} from './template-types.js';
import {
  dispatchTemplatesRegistered,
  onTemplatesRegistered,
} from './template-events.js';
import { fail } from './fail.js';
import type { ComponentStyles } from './element/style-catalog.js';
import {
  noteStaticHosts,
  queueCatalogStyles,
  styleCatalogBridge,
} from './element/style-catalog-contract.js';

import {
  TEMPLATE_META_VERSION,
  type TemplateMeta,
} from './template-types.js';
import { validateTemplateAttributeRoots } from './template-roots.js';

import { registerTrustedTemplateBlock } from './trusted-types-policy.js';
import { noteTemplateRead, templateCacheHooks } from './template-cache-contract.js';

const WEBUI_DATA_ID = 'webui-data';
const HYDRATION_COMPLETE_EVENT = 'webui:hydration-complete';
const noopRelease = (): void => {};
const normalizedTemplates = new WeakSet<TemplateMeta>();
let webuiDataLoaded = false;
let holdStaticBootstrap = false;
let heldStaticBootstrap: Record<string, unknown> | undefined;

type PendingTemplateDefinition = readonly [
  ctor: Function,
  define: (ctor: Function, tagName: string, meta: TemplateMeta) => void,
];

/** Authored definitions waiting for runtime startup or compiled metadata. */
const pendingTemplateDefinitions = new Map<string, PendingTemplateDefinition>();
export let templateRuntimeReady = false;

/** Enable authored definitions, returning whether rendering was newly started. */
export function activateTemplateDefinitions(): boolean {
  if (templateRuntimeReady) return false;
  templateRuntimeReady = true;
  for (const tag of pendingTemplateDefinitions.keys()) {
    completeTemplateDefinition(tag);
  }
  return true;
}

function completeTemplateDefinition(tag: string): void {
  const pending = pendingTemplateDefinitions.get(tag);
  if (!pending) return;
  const meta = getTemplate(tag);
  if (!meta) return;
  pendingTemplateDefinitions.delete(tag);
  pending[1](pending[0], tag, meta);
}
let prepareResources: (
  (templates: Record<string, TemplateMeta>) => Promise<void> | undefined
) | undefined;
type DefinitionPreparation = (
  templates: Record<string, TemplateMeta>,
  names: readonly string[],
) => Promise<void> | undefined;
let prepareDefinitions: DefinitionPreparation | null | undefined;

/** Attach client-mount resource preparation without a second registry listener. */
export function installTemplateResourcePreparation(
  prepare: NonNullable<typeof prepareResources>,
): void {
  prepareResources = prepare;
}

/** Null permanently hands definition readiness to the installed host runtime. */
export function installTemplateDefinitionPreparation(
  prepare: DefinitionPreparation | null,
): void {
  noteStaticHosts();
  if (prepareDefinitions !== null) prepareDefinitions = prepare;
}

function registerStyles(value: unknown): void {
  if (styleCatalogBridge) styleCatalogBridge[3](value);
  else queueCatalogStyles(value);
}

function acceptTemplateData(
  templates: Record<string, TemplateMeta>,
  componentStyles?: ComponentStyles,
): string[] {
  styleCatalogBridge?.[1](componentStyles);
  const names = prepareTemplateData(templates);
  templateCacheHooks?.accept(templates);
  if (componentStyles) {
    if (styleCatalogBridge) styleCatalogBridge[2](componentStyles);
    else queueCatalogStyles(componentStyles);
  }
  const registry = (window.__webui ??= {}).templates ??= {};
  for (let i = 0; i < names.length; i++) {
    const tag = names[i];
    registry[tag] = templates[tag];
  }
  if (templateRuntimeReady) {
    for (let i = 0; i < names.length; i++) {
      completeTemplateDefinition(names[i]);
    }
  }
  return names;
}

let registryInstalled = false;

/** Install this realm's renderer resource bridge once. Pure API imports do not install it. */
export function installTemplateRegistry(): void {
  if (typeof window > 'u' || !window.addEventListener || registryInstalled) return;
  registryInstalled = true;
  if (window.__webui?.componentStyles) registerStyles(window.__webui.componentStyles);
  onTemplatesRegistered((detail) => {
    const styles = styleCatalogBridge
      ? styleCatalogBridge[0](detail.componentStyles)
      : detail.componentStyles as ComponentStyles | undefined;
    const templates = detail.templates;
    const names = acceptTemplateData(templates, styles);
    const definitions = detail.waitUntil
      ? prepareDefinitions?.(templates, names)
      : undefined;
    const ready = definitions
      ? definitions.then(() => prepareResources?.(templates))
      : prepareResources?.(templates);
    if (ready) detail.waitUntil?.(ready);
  });
  window.__webuiPrepareTemplates = (values) => {
    const templates = values as Record<string, TemplateMeta>;
    prepareTemplateData(templates);
    templateCacheHooks?.accept(templates);
  };
  window.addEventListener(
    HYDRATION_COMPLETE_EVENT,
    releaseNonRoutedSSRBootstrapState,
    { once: true },
  );
}

declare global {
  interface WebUIRuntimeGlobal {
    /**
     * Base URL or path, ending in `/`, of compiler-emitted assets when they are
     * not served relative to the document. It may be relative to the document.
     */
    assetBase?: string;
    buildId?: string;
    /** Hex bitset of compiled templates this document holds. */
    inventory?: string;
    styleInventory?: string;
    inventoryEpoch?: number;
    /** CSP nonce for scripts and styles the runtime inserts. */
    nonce?: string;
    state?: Record<string, unknown>;
    templates?: Record<string, TemplateMeta>;
    componentAssetStyles?: Record<string, readonly string[]>;
    templateHostExclusions?: Set<string>;
    componentStyles?: ComponentStyles;
    [key: string]: unknown;
  }

  interface Window {
    /** Consolidated SSR metadata loaded from `#webui-data` or partial responses. */
    __webui?: WebUIRuntimeGlobal;
    __webuiDocumentLinks?: typeof import('./element/styles.js').documentLinks;
    __webuiCaptureStyles?: (nodes: ArrayLike<Node>) => void;
    __webuiRegisterComponentStyles?: (value: unknown, resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined) => Promise<void> | undefined;
    __webuiPrepareTemplates?: (templates: Record<string, unknown>) => void;
    /**
     * Installed by the style runtime: prepare the stylesheets of component style
     * roots. `priority: 'low'` prepares them speculatively, once the window
     * has loaded; until then the result has nothing to wait for.
     */
    __webuiPrepareResources?: (
      ids: readonly string[],
      priority?: RequestPriority,
    ) => Promise<void> | undefined;
    /**
     * Installed by the style runtime: preload base-relative stylesheet paths, shared
     * with later style registration. `priority: 'low'` preloads speculatively,
     * once the window has loaded; until then the result has nothing to wait for.
     */
    __webuiPreloadStyles?: (
      hrefs: readonly string[],
      priority?: RequestPriority,
    ) => Promise<void> | undefined;
    /** Installed by the optional lazy runtime: warm one eager/idle lazy region pack and its scripts. */
    __webuiPrefetchLazy?: (
      region: string,
      url: string,
      styles?: readonly string[],
    ) => void;
    __webuiCollectTemplates?: (keep?: readonly string[]) => number;
    __webuiRetainTemplate?: (tag: string) => unknown;
  }
}

/**
 * Return the normalized template metadata for a component tag.
 *
 * The first lookup lazily loads the SSR data block so components can hydrate
 * without every app eagerly parsing route/template metadata at startup.
 */
export function getTemplate(name: string): TemplateMeta | undefined {
  let meta = window.__webui?.templates?.[name];
  if (!meta) {
    loadWebUIDataBlock();
    meta = window.__webui?.templates?.[name];
  }
  meta ??= templateCacheHooks?.lookup(name);
  if (meta) {
    normalizeTemplate(name, meta);
    noteTemplateRead();
    return templateCacheHooks?.retain(name, meta) ?? meta;
  }
  return meta;
}

/** Return the complete template registry, loading SSR data if needed. */
export function getTemplateRegistry(): Record<string, TemplateMeta> | undefined {
  loadWebUIDataBlock();
  return window.__webui?.templates;
}

/**
 * Register template metadata and optional component styles at runtime.
 *
 * Used by component assets and tests. Registration also lets the dormant-host
 * runtime claim newly available scriptless templates.
 * This accepts trusted compiler output, not user HTML or request state. Under
 * Trusted Types it grants the immutable static HTML permission to enter DOM sinks.
 */
export function registerTemplateData(
  templates: Record<string, TemplateMeta>,
  componentStylesValue?: ComponentStyles | unknown,
  removed?: never,
): void {
  if (removed !== undefined) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'Pass component styles as the second argument.'
        : 'Invalid.',
    );
  }
  const componentStyles = styleCatalogBridge
    ? styleCatalogBridge[0](componentStylesValue)
    : componentStylesValue as ComponentStyles | undefined;
  if (acceptTemplateData(templates, componentStyles).length > 0) {
    // Styles were already accepted above; listeners only need the templates.
    dispatchTemplatesRegistered(templates);
  }
}

function prepareTemplateData(
  templates: Record<string, TemplateMeta>,
): string[] {
  const names = Object.keys(templates);
  for (let i = 0; i < names.length; i++) {
    const name = names[i];
    normalizeTemplate(name, templates[name]);
  }
  return names;
}

/**
 * Prepare compiled component asset metadata before publishing the asset's resources.
 */
export function prepareAssetTemplateData(
  templates: Record<string, TemplateMeta>,
): void {
  prepareTemplateData(templates);
}

/**
 * Hold an authored definition until rendering starts and compiled metadata arrives.
 *
 * Internal to the framework package; the public registration surface remains
 * `TemplateElement.define()`.
 */
export function deferTemplateDefinition(
  tagName: string,
  ctor: Function,
  define: (ctor: Function, tagName: string, meta: TemplateMeta) => void,
): void {
  const pending = pendingTemplateDefinitions.get(tagName);
  if (pending) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `<${tagName}> ${pending[0] === ctor ? 'is already pending definition.' : 'already has a pending authored definition.'}`
        : 'Pending.',
    );
  }
  pendingTemplateDefinitions.set(tagName, [ctor, define]);
}

/**
 * Whether an authored definition for this tag is waiting for rendering or its
 * compiled metadata, so it is declared but not yet a custom element.
 */
export function hasPendingTemplateDefinition(tagName: string): boolean {
  return pendingTemplateDefinitions.has(tagName);
}

/** Merge a compiler-emitted hexadecimal inventory delta without clearing existing bits. */
export function mergeInventoryBits(current = '', delta = ''): string {
  if (!delta) return current;
  let merged = '';
  for (let i = 0; i < current.length || i < delta.length; i++) {
    merged += (parseInt(current[i], 16) | parseInt(delta[i], 16)).toString(16);
  }
  return merged;
}

function buildMismatch(): never {
  fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? 'Resources use different builds. Reload the document.'
      : 'Build mismatch.',
  );
}

function normTemplate(x: TemplateMeta, e: boolean): string {
  return JSON.stringify(e ? Object.assign({ h: 0, se: 0 }, x, { h: 0, se: 0 }) : x);
}

function loadWebUIDataBlock(): void {
  if (webuiDataLoaded || window.__webui?.state !== undefined || typeof document > 'u') return;
  const el = document.getElementById(WEBUI_DATA_ID);
  if (!el && document.readyState === 'loading') return;
  const text = el?.textContent;
  let componentStyles: ComponentStyles | undefined;
  if (text) {
    const prev = window.__webui;
    const parsed = JSON.parse(text) as NonNullable<Window['__webui']>;
    if (prev?.buildId && parsed.buildId && prev.buildId !== parsed.buildId) buildMismatch();
    if (prev) {
      const { templates: pt, inventory: pi, styleInventory: psi, componentStyles: ps } = prev;
      const incoming = parsed.templates;
      let mergedTemplates = pt;
      if (pt && incoming) {
        mergedTemplates = { ...pt };
        const tags = Object.keys(incoming);
        for (let i = 0; i < tags.length; i++) {
          const t = tags[i], cur = pt[t], next = incoming[t];
          if (cur && cur !== next) {
            const e = cur.se !== next.se;
            if ((e && (cur.se ? cur : next).h) || normTemplate(cur, e) !== normTemplate(next, e)) buildMismatch();
          }
          if (!cur || (cur.se && !next.se)) mergedTemplates[t] = next;
        }
      }
      const ns = parsed.componentStyles;
      const mergeStyles = ps && !styleCatalogBridge && !window.__webuiRegisterComponentStyles;
      if (mergeStyles && ns && ps.strategy !== ns.strategy) buildMismatch();
      Object.assign(prev, parsed);
      if (mergedTemplates) prev.templates = mergedTemplates;
      if (pi) prev.inventory = mergeInventoryBits(pi, parsed.inventory);
      if (psi) prev.styleInventory = mergeInventoryBits(psi, parsed.styleInventory);
      if (mergeStyles) {
        if (ns) {
          const nr = ns.resources, pr = ps.resources, ids = Object.keys(pr);
          for (let i = 0; i < ids.length; i++) {
            const id = ids[i], p = pr[id];
            if (!Object.hasOwn(nr, id) || ((nr[id] as { css?: unknown }).css === null && (p as { css?: unknown }).css != null)) nr[id] = p;
          }
          Object.assign(ns.closures, ps.closures);
        } else prev.componentStyles = ps;
      }
    } else {
      window.__webui = parsed;
    }
    componentStyles = parsed.componentStyles;
  }
  el?.remove();
  webuiDataLoaded = true;
  if (componentStyles !== undefined) registerStyles(componentStyles);
}

/**
 * Read initial server-projected state from `#webui-data` while the startup
 * bootstrap window remains open, or `undefined` once released.
 */
export function getSSRState<T = Record<string, unknown>>(): Readonly<T> | undefined;
export function getSSRState<T = unknown>(key: string): T | undefined;
export function getSSRState(key?: string): unknown {
  if (typeof window > 'u') return undefined;
  loadWebUIDataBlock();
  const s = window.__webui?.state;
  return !s || key === undefined ? s : Object.hasOwn(s, key) ? s[key] : undefined;
}

let activeLeases: Set<() => void> | undefined;

/**
 * Hold `window.__webui.state` open across an asynchronous component-definition
 * import so late-upgrading SSR elements receive their server state.
 *
 * When `work` is given, the lease releases automatically once `work` settles.
 * Every lease is always bounded by a finite safety timeout (`timeoutMs`,
 * defaulting to `15_000` ms whenever omitted, non-positive, or non-finite, and
 * clamped to the 32-bit timer limit). Returns an idempotent manual release
 * function.
 */
export function retainSSRState(
  work?: PromiseLike<unknown>,
  timeoutMs = 15_000,
): () => void {
  if (typeof window > 'u') return noopRelease;
  loadWebUIDataBlock();
  const loading = typeof document < 'u' && document.readyState === 'loading' && !webuiDataLoaded;
  const bag = (loading ? (window.__webui ??= {}) : window.__webui) as ({
    state?: Record<string, unknown>;
    chain?: unknown;
    templateHostExclusions?: Set<string>;
    _sl?: number;
    _rb?: () => void;
    _sc?: () => void;
  } | undefined);
  if (!bag || (bag.state === undefined && !loading)) return noopRelease;
  const leases = activeLeases ??= new Set();
  bag._sl = (bag._sl ?? 0) + 1;
  bag._sc ??= () => { for (const fn of [...leases]) fn(); };
  let timer: ReturnType<typeof setTimeout> | undefined;
  const finish = (timedOut?: boolean): void => {
    if (!leases.delete(release)) return;
    if (timer !== undefined) clearTimeout(timer);
    if (bag._sl && !--bag._sl) {
      delete bag._sl;
      delete bag._sc;
      if (bag._rb) bag._rb();
      else if (timedOut && !templateRuntimeReady && bag.chain === undefined && !bag.templateHostExclusions) {
        delete bag.state;
      }
    }
  };
  const release = (): void => finish();
  leases.add(release);
  const delay = Math.min(timeoutMs > 0 && Number.isFinite(timeoutMs) ? timeoutMs : 15_000, 2_147_483_647);
  timer = setTimeout(() => finish(true), delay);
  (timer as { unref?: () => void }).unref?.();
  work?.then(release, release);
  return release;
}

/** Return live SSR bootstrap state, or the one-shot copy held for deferred static hosts. */
export function staticBootstrapState(): Record<string, unknown> | undefined {
  return window.__webui?.state ?? heldStaticBootstrap;
}

/** Hold or clear the one-shot bootstrap state across startup for deferred static hosts. */
export function setStaticBootstrapHold(hold: boolean): void {
  if (hold) noteStaticHosts();
  holdStaticBootstrap = hold;
  if (!hold) heldStaticBootstrap = undefined;
}

export function releaseSSRBootstrapState(): void {
  const runtime = window.__webui as (WebUIRuntimeGlobal & { _sc?: () => void }) | undefined;
  if (!runtime) return;
  runtime._sc?.();
  delete runtime._sc;
  delete runtime._sl;
  delete runtime._rb;
  if (holdStaticBootstrap) heldStaticBootstrap = runtime.state;
  delete runtime.state;
  if (window.__webuiRegisterComponentStyles) {
    delete runtime.componentStyles;
  }
}

/** Release only on non-routed pages; the router owns routed startup state. */
export function releaseNonRoutedSSRBootstrapState(): void {
  const runtime = window.__webui;
  if (!runtime || runtime.chain !== undefined) return;
  if (runtime._sl || runtime.templateHostExclusions) runtime._rb = releaseNonRoutedSSRBootstrapState;
  else { delete runtime._rb; releaseSSRBootstrapState(); }
}

declare const __WEBUI_DEV__: boolean;

function normalizeTemplate(name: string, meta: TemplateMeta): void {
  if (meta?.f && (meta.f !== name || typeof meta.o !== 'string' || meta.sd || meta.th)) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid fragment "${name}". Rebuild matching artifacts.` : 'Invalid.');
  }
  if (normalizedTemplates.has(meta)) return;
  if (typeof meta !== 'object' || typeof meta?.h !== 'string') {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid compiled template <${name}>. Rebuild matching artifacts.` : 'Invalid.');
  }
  if (meta.v !== TEMPLATE_META_VERSION) {
    fail(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Unsupported template metadata version for <${name}>. Rebuild matching artifacts.` : 'Invalid.');
  }
  if (meta.tr !== undefined && meta.ta === undefined) validateTemplateAttributeRoots(meta);
  registerTrustedTemplateBlock(meta);
  const blocks = meta.b;
  if (blocks) for (let i = 0; i < blocks.length; i++) registerTrustedTemplateBlock(blocks[i]);
  normalizedTemplates.add(meta);
}
