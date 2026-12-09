// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/** One addressable component stylesheet definition. */
export type ComponentStyleResource = (
  | { kind: 'link'; href: string }
  | { kind: 'style'; css: string | null; sheet?: CSSStyleSheet | false }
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

type InlineStyleHarvester = (
  roots: Document | ArrayLike<Node | null>,
  catalog: DocumentCatalog,
  target?: { css: string | null },
) => void;

let inlineStyleHarvester: InlineStyleHarvester | undefined;

/** Connect the DOM style harvester when the styles runtime is installed. */
export function setInlineStyleHarvester(harvester: InlineStyleHarvester): void {
  inlineStyleHarvester = harvester;
}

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

export function fail(message: string): never {
  throw new Error(`[WebUI] ${message}`);
}

/** Validate and detach a componentStyles payload before any registry mutation. */
export function prepareComponentStyles(value: unknown): ComponentStyles | undefined {
  if (value === undefined) return undefined;
  if (!isObject(value) || value.version !== 1) fail('componentStyles must use version 1.');
  const { strategy, resources: rawResources, closures: rawClosures } = value;
  if (strategy !== 'link' && strategy !== 'style' && strategy !== 'module') {
    fail('componentStyles strategy must be "link", "style", or "module".');
  }
  if (!isObject(rawResources) || !isObject(rawClosures)) {
    fail('componentStyles resources and closures must be objects.');
  }

  const resources: Record<string, ComponentStyleResource> = Object.create(null);
  for (const id in rawResources) {
    if (!Object.hasOwn(rawResources, id)) continue;
    const resource = rawResources[id];
    let prepared: ComponentStyleResource | undefined;
    if (id && isObject(resource) && resource.kind === strategy) {
      const { href, css, specifier } = resource;
      const hasCss = typeof css === 'string';
      prepared =
        strategy === 'link'
          ? isNonEmptyString(href) ? { kind: strategy, href } : undefined
          : strategy === 'style'
            ? hasCss || css === null ? { kind: strategy, css } : undefined
            : hasCss && isNonEmptyString(specifier)
              ? { kind: strategy, specifier, css }
              : undefined;
    }
    if (!prepared) fail(`Invalid component style resource "${id}".`);
    const rawMembers = (resource as Record<string, unknown>).members;
    if (rawMembers !== undefined) {
      if (
        !Array.isArray(rawMembers) ||
        rawMembers.length < 2 ||
        rawMembers.some(member => !isNonEmptyString(member)) ||
        new Set(rawMembers).size !== rawMembers.length
      ) {
        fail(`Invalid component style resource members "${id}".`);
      }
      prepared.members = [...rawMembers] as string[];
    }
    resources[id] = prepared;
  }

  const closures: Record<string, string[]> = Object.create(null);
  for (const root in rawClosures) {
    if (!Object.hasOwn(rawClosures, root)) continue;
    const closure = rawClosures[root];
    if (!root || !Array.isArray(closure) || closure.some(id => !isNonEmptyString(id))) {
      fail(`Invalid component style closure "${root}".`);
    }
    closures[root] = [...closure] as string[];
  }
  return { version: 1, strategy, resources, closures };
}

/** Validate a required componentStyles payload. */
export function requireComponentStyles(value: unknown): ComponentStyles {
  return prepareComponentStyles(value) ?? fail('componentStyles is required.');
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
    if (current.kind === 'style' && current.css === null && next.kind === 'style' && next.css !== null) {
      inlineStyleHarvester?.(document, catalog, current);
    }
    if (!sameComponentStyleResource(current, next)) {
      fail(`Conflicting component style resource "${id}".`);
    }
  }
  for (const id in styles.closures) {
    const current = catalog.closures.get(id);
    if (current && !sameComponentStyleClosure(current, styles.closures[id])) {
      fail(`Conflicting component style closure "${id}".`);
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
  for (const id in styles.resources) {
    const incoming = styles.resources[id];
    const current = catalog.resources.get(id);
    if (!current) {
      catalog.resources.set(id, incoming);
      if (incoming.kind === 'style' && incoming.css === null) catalog.pendingInline++;
    } else if (incoming.kind === 'style' && incoming.css !== null) {
      resolveInlineStyle(catalog, id, incoming.css);
    }
  }
  for (const id in styles.closures) {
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
