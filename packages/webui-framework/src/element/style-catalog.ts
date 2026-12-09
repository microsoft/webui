// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** One addressable component stylesheet definition. */
export type ComponentStyleResource = (
  | { kind: 'link'; href: string }
  | { kind: 'style'; css: string | null }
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
  pendingInline: number;
}

const catalogs = new WeakMap<Document, DocumentCatalog>();

/** Share stylesheet definitions without loading the DOM installation runtime. */
export function catalogFor(document: Document): DocumentCatalog {
  let catalog = catalogs.get(document);
  if (!catalog) {
    catalog = {
      resources: new Map(),
      closures: new Map(),
      pendingInline: 0,
    };
    catalogs.set(document, catalog);
  }
  return catalog;
}

/** Return an existing catalog without allocating one. */
export const existingCatalogFor = (document: Document): DocumentCatalog | undefined => catalogs.get(document);

/** Populate a deferred inline style resource once harvested from an SSR `<style>` element. */
export function resolveInlineStyle(catalog: DocumentCatalog, id: string, css: string): void {
  const resource = catalog.resources.get(id);
  if (resource?.kind === 'style' && resource.css === null) {
    resource.css = css;
    catalog.pendingInline--;
  }
}

function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/** Compare prepared resources without allocating serialized copies. */
export function sameComponentStyleResource(
  current: ComponentStyleResource,
  next: ComponentStyleResource,
): boolean {
  if (current === next) return true;
  const currentMembers = current.members;
  const nextMembers = next.members;
  if (
    currentMembers !== nextMembers &&
    (!currentMembers || !nextMembers || !sameComponentStyleClosure(currentMembers, nextMembers))
  ) {
    return false;
  }
  if (current.kind !== next.kind) return false;
  return current.kind === 'link'
    ? current.href === (next as typeof current).href
    : current.kind === 'style'
      ? current.css === (next as typeof current).css || current.css === null || (next as typeof current).css === null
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

function invalidResource(id: string): Error {
  return new Error(`[WebUI] Invalid component style resource "${id}".`);
}

/** Validate and detach a componentStyles payload before any registry mutation. */
export function prepareComponentStyles(value: unknown): ComponentStyles | undefined {
  if (value === undefined) return undefined;
  if (!isObject(value) || value.version !== 1) {
    throw new Error('[WebUI] componentStyles must use version 1.');
  }
  if (value.strategy !== 'link' && value.strategy !== 'style' && value.strategy !== 'module') {
    throw new Error('[WebUI] componentStyles strategy must be "link", "style", or "module".');
  }
  if (!isObject(value.resources) || !isObject(value.closures)) {
    throw new Error('[WebUI] componentStyles resources and closures must be objects.');
  }

  const strategy = value.strategy;
  const resources: Record<string, ComponentStyleResource> = {};
  for (const id of Object.keys(value.resources)) {
    const resource = value.resources[id];
    if (!id || !isObject(resource) || resource.kind !== strategy) throw invalidResource(id);
    let members: string[] | undefined;
    if (resource.members !== undefined) {
      if (
        !Array.isArray(resource.members) ||
        resource.members.length < 2 ||
        resource.members.some(member => typeof member !== 'string' || !member) ||
        new Set(resource.members).size !== resource.members.length
      ) {
        throw new Error(`[WebUI] Invalid component style resource members "${id}".`);
      }
      members = [...resource.members] as string[];
    }
    const { kind, href, css, specifier } = resource;
    let prepared: ComponentStyleResource;
    if (kind === 'link' && typeof href === 'string' && href) {
      prepared = { kind, href };
    } else if (kind === 'style' && (typeof css === 'string' || css === null)) {
      prepared = { kind, css };
    } else if (kind === 'module' && typeof css === 'string' && typeof specifier === 'string' && specifier) {
      prepared = { kind, specifier, css };
    } else {
      throw invalidResource(id);
    }
    if (members) prepared.members = members;
    resources[id] = prepared;
  }

  const closures: Record<string, string[]> = {};
  for (const root of Object.keys(value.closures)) {
    const closure = value.closures[root];
    if (!root || !Array.isArray(closure)) {
      throw new Error(`[WebUI] Invalid component style closure "${root}".`);
    }
    closures[root] = closure.map((id) => {
      if (typeof id !== 'string' || !id) {
        throw new Error(`[WebUI] Invalid resource ID in component style closure "${root}".`);
      }
      return id;
    });
  }
  return { version: 1, strategy, resources, closures };
}

/** Validate a required componentStyles payload. */
export function requireComponentStyles(value: unknown): ComponentStyles {
  const styles = prepareComponentStyles(value);
  if (!styles) {
    throw new Error('[WebUI] componentStyles is required.');
  }
  return styles;
}

/** Check a prepared payload for conflicts without publishing any definitions. */
export function validateComponentStylesRegistration(
  styles: ComponentStyles | undefined,
  document: Document = globalThis.document,
): void {
  if (!styles) return;
  const catalog = catalogFor(document);
  checkConflicts(catalog.resources, styles.resources, sameComponentStyleResource, 'resource');
  checkConflicts(catalog.closures, styles.closures, sameComponentStyleClosure, 'closure');
}

function checkConflicts<T>(
  installed: ReadonlyMap<string, T>,
  incoming: Record<string, T>,
  same: (current: T, next: T) => boolean,
  kind: string,
): void {
  for (const id of Object.keys(incoming)) {
    const current = installed.get(id);
    if (current !== undefined && !same(current, incoming[id])) {
      throw new Error(`[WebUI] Conflicting component style ${kind} "${id}".`);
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
  const catalog = catalogFor(document);
  for (const id of Object.keys(styles.resources)) {
    const incoming = styles.resources[id];
    const current = catalog.resources.get(id);
    if (!current) {
      catalog.resources.set(id, incoming);
      if (incoming.kind === 'style' && incoming.css === null) catalog.pendingInline++;
    } else if (incoming.kind === 'style' && incoming.css !== null) {
      resolveInlineStyle(catalog, id, incoming.css);
    }
  }
  for (const id of Object.keys(styles.closures)) {
    if (!catalog.closures.has(id)) catalog.closures.set(id, styles.closures[id]);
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
export function registerComponentStyles(value: unknown, document?: Document): void {
  registerComponentStyleCatalog(value, document);
}

/** Return whether one owning Document already knows an exact resource ID. */
export function hasRegisteredComponentStyleResource(
  id: string,
  document: Document = globalThis.document,
): boolean {
  return existingCatalogFor(document)?.resources.has(id) === true;
}

/** Whether one component has registered style resources to install. */
export function hasComponentStyleWork(
  rootId: string,
  document: Document = globalThis.document,
): boolean {
  return (existingCatalogFor(document)?.closures.get(rootId)?.length ?? 0) > 0;
}
