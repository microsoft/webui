// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from '../fail.js';
import {
  installStyleCatalogBridge,
  isPendingInline,
  type StyleCatalogBridge,
} from './style-catalog-contract.js';
export { fail, isPendingInline };

/** One addressable component stylesheet definition. */

export type ComponentStyleResource = (
  | { kind: 'link'; href: string }
  | { kind: 'style'; css: string | null; sheet?: CSSStyleSheet | false; p?: string }
  | { kind: 'module'; specifier: string; css: string }
) & {
  /** Component resource IDs whose rules this bundled resource covers. */
  members?: string[];
};

/** Versioned stylesheet catalog shared by server and client registration paths. */
export interface ComponentStyles {
  version: 1;
  strategy: 'link' | 'style' | 'module';
  resources: Record<string, ComponentStyleResource>;
  closures: Record<string, string[]>;
}

/** Document-owned definitions shared by bootstrap and stylesheet installation. */
export interface DocumentCatalog {
  readonly resources: Map<string, ComponentStyleResource>;
  readonly closures: Map<string, readonly string[]>;
  p: number;
  /** Bitmask of resource kinds seen in this document: 1=link, 2=style, 4=module. */
  k: number;
}

const catalogs = new WeakMap<Document, DocumentCatalog>();

/** Share stylesheet definitions without loading the DOM installation runtime. */
export function catalogFor(document: Document): DocumentCatalog {
  let c = catalogs.get(document);
  if (!c) catalogs.set(document, c = { resources: new Map(), closures: new Map(), p: 0, k: 0 });
  return c;
}

/** Return an existing catalog without allocating one. */
export const existingCatalogFor = (document: Document): DocumentCatalog | undefined => catalogs.get(document);

type InlineStyleHarvester = (
  roots: Document | ArrayLike<Node | null>,
  catalog: DocumentCatalog,
  target?: { css: string | null },
) => void;

let inlineStyleHarvester: InlineStyleHarvester | undefined;
let deferred: Document | undefined;

/** Connect the DOM style harvester when the styles runtime is installed. */
export function setInlineStyleHarvester(harvester?: InlineStyleHarvester): void {
  inlineStyleHarvester = harvester;
  const doc = harvester && deferred;
  if (doc) {
    deferred = undefined;
    harvester(doc, existingCatalogFor(doc)!);
  }
}

/** Populate a deferred inline style resource once harvested from an SSR `<style>` element. */
export function resolveInlineStyle(catalog: DocumentCatalog, id: string, css: string): void {
  const resource = catalog.resources.get(id);
  if (isPendingInline(resource)) {
    if (resource.p !== undefined && resource.p !== css) {
      failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Conflicting component style resource "${id}".` : undefined);
    }
    (resource as { css: string | null }).css = css;
    resource.p = undefined;
    catalog.p--;
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value !== '';
}

/** Compare prepared resources without allocating serialized copies. */
export function sameComponentStyleResource(
  current: ComponentStyleResource,
  next: ComponentStyleResource,
): boolean {
  if (current === next) return true;
  if (current.kind !== next.kind) return false;
  const currentMembers = current.members;
  const nextMembers = next.members;
  if (
    currentMembers !== nextMembers &&
    (!currentMembers || !nextMembers || !sameComponentStyleClosure(currentMembers, nextMembers))
  ) {
    return false;
  }
  if (current.kind === 'style') {
    const a = current.css ?? current.p;
    const b = (next as typeof current).css;
    return a == null || b === null || a === b;
  }
  return current.kind === 'link'
    ? current.href === (next as typeof current).href
    : current.specifier === (next as typeof current).specifier && current.css === (next as typeof current).css;
}

/** Compare closures without allocating serialized copies. */
export function sameComponentStyleClosure(
  current: readonly string[],
  next: readonly string[],
): boolean {
  return current === next ||
    (current.length === next.length && current.every((id, index) => id === next[index]));
}

function failStyle(message?: string): never {
  fail(message ?? 'Invalid styles.');
}

const styleCatalogBridge: StyleCatalogBridge = [
  prepareComponentStyles,
  validateComponentStylesRegistration,
  registerPreparedComponentStyles,
  registerComponentStyleCatalog,
  hasComponentStyleWork,
  (id, doc) => catalogs.get(doc)?.resources.get(id)?.kind,
];

/** Connect the full catalog implementation into the dependency-free contract. */
export function ensureStyleCatalogBridge(): void {
  installStyleCatalogBridge(styleCatalogBridge);
}

declare const __WEBUI_DEV__: boolean;

/** Validate and detach a componentStyles payload before any registry mutation. */
export function prepareComponentStyles(value: unknown): ComponentStyles | undefined {
  if (value === undefined) return undefined;
  if (!isObject(value) || value.version !== 1) {
    failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'componentStyles must use version 1.' : undefined);
  }
  const { strategy, resources: rawResources, closures: rawClosures } = value;
  if (strategy !== 'link' && strategy !== 'style' && strategy !== 'module') {
    failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'componentStyles strategy must be "link", "style", or "module".' : undefined);
  }
  if (!isObject(rawResources) || !isObject(rawClosures)) {
    failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'componentStyles resources and closures must be objects.' : undefined);
  }

  const resources: Record<string, ComponentStyleResource> = Object.create(null);
  for (const id of Object.keys(rawResources)) {
    const resource = rawResources[id];
    let prepared: ComponentStyleResource | undefined;
    if (id && isObject(resource)) {
      const { kind, href, css, specifier } = resource;
      const hasCss = typeof css === 'string';
      prepared =
        kind === 'link'
          ? isNonEmptyString(href) ? { kind, href } : undefined
          : kind === 'style'
            ? hasCss || css === null ? { kind, css } : undefined
            : kind === 'module' && hasCss && isNonEmptyString(specifier)
              ? { kind, specifier, css }
              : undefined;
    }
    if (!prepared) failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid component style resource "${id}".` : undefined);
    const rawMembers = (resource as Record<string, unknown>).members;
    if (rawMembers !== undefined) {
      if (
        !Array.isArray(rawMembers) ||
        rawMembers.length < 2 ||
        !rawMembers.every(isNonEmptyString) ||
        new Set(rawMembers).size !== rawMembers.length
      ) {
        failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid component style resource members "${id}".` : undefined);
      }
      prepared.members = [...rawMembers] as string[];
    }
    resources[id] = prepared;
  }

  const closures: Record<string, string[]> = Object.create(null);
  for (const root of Object.keys(rawClosures)) {
    const closure = rawClosures[root];
    if (!root || !Array.isArray(closure) || !closure.every(isNonEmptyString)) {
      failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Invalid component style closure "${root}".` : undefined);
    }
    closures[root] = [...closure] as string[];
  }
  return { version: 1, strategy, resources, closures };
}

/** Validate a required componentStyles payload. */
export function requireComponentStyles(value: unknown): ComponentStyles {
  return prepareComponentStyles(value)
    ?? failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? 'componentStyles is required.' : undefined);
}

/** Whether `outer` (including any bundled `members`) covers every ID in `inner`. */
function isClosureCoveredBy(
  catalog: DocumentCatalog,
  outer: readonly string[],
  inner: readonly string[],
  extra?: Record<string, ComponentStyleResource>,
): boolean {
  return inner.every(t => outer.includes(t) || outer.some(id => (catalog.resources.get(id) ?? extra?.[id])?.members?.includes(t)));
}

/** Check a prepared payload for conflicts without publishing any definitions. */
export function validateComponentStylesRegistration(
  styles: ComponentStyles | undefined,
  document: Document = globalThis.document,
): void {
  const catalog = styles && existingCatalogFor(document);
  if (!catalog) return;
  for (const id in styles.resources) {
    const current = catalog.resources.get(id);
    if (!current) continue;
    const next = styles.resources[id];
    if (isPendingInline(current) && next.kind === 'style' && next.css !== null) {
      inlineStyleHarvester?.(document, catalog, current);
    }
    if (!sameComponentStyleResource(current, next)) {
      failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Conflicting component style resource "${id}".` : undefined);
    }
  }
  for (const id in styles.closures) {
    const current = catalog.closures.get(id);
    const next = styles.closures[id];
    if (
      current
      && !sameComponentStyleClosure(current, next)
      && !isClosureCoveredBy(catalog, current, next, styles.resources)
      && !isClosureCoveredBy(catalog, next, current, styles.resources)
    ) {
      failStyle(typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__ ? `Conflicting component style closure "${id}".` : undefined);
    }
  }
}

/**
 * Publish a prepared payload after its conflicts have been validated.
 *
 * Internal registration paths use this to avoid cloning the payload again.
 */
export function registerPreparedComponentStyles(
  styles: ComponentStyles,
  document: Document = globalThis.document,
): void {
  ensureStyleCatalogBridge();
  const catalog = catalogFor(document);
  for (const id in styles.resources) {
    const incoming = styles.resources[id];
    const current = catalog.resources.get(id);
    if (!current) {
      catalog.resources.set(id, incoming);
      catalog.k |= 1 << 'lsm'.indexOf(incoming.kind[0]);
      if (isPendingInline(incoming)) catalog.p++;
    } else if (incoming.kind === 'style' && incoming.css !== null) {
      if (inlineStyleHarvester) resolveInlineStyle(catalog, id, incoming.css);
      else if (isPendingInline(current)) {
        current.p = incoming.css;
        deferred = document;
      }
    }
  }
  for (const id in styles.closures) {
    const current = catalog.closures.get(id), next = styles.closures[id];
    if (!current || (!sameComponentStyleClosure(current, next) && !isClosureCoveredBy(catalog, current, next))) {
      catalog.closures.set(id, next);
    }
  }
}

/** Publish validated definitions and return the detached catalog for resource preparation. */
export function registerComponentStyleCatalog(
  value: ComponentStyles | unknown,
  document: Document = globalThis.document,
): ComponentStyles {
  const styles = requireComponentStyles(value);
  validateComponentStylesRegistration(styles, document);
  registerPreparedComponentStyles(styles, document);
  return styles;
}

/** Validate and publish definitions and ordered closures for one owning Document. */
export const registerComponentStyles: (value: unknown, document?: Document) => void =
  registerComponentStyleCatalog;

/** Return whether one owning Document already knows an exact resource ID. */
export const hasRegisteredComponentStyleResource = (
  id: string,
  document: Document = globalThis.document,
): boolean => existingCatalogFor(document)?.resources.has(id) === true;

/** Whether one component has registered style resources to install. */
export function hasComponentStyleWork(
  rootId: string,
  document: Document = globalThis.document,
  onlyModule = false,
): boolean {
  const catalog = existingCatalogFor(document);
  const closure = catalog?.closures.get(rootId);
  return !!closure?.length && (!onlyModule || closure.some(id => catalog!.resources.get(id)?.kind === 'module'));
}
