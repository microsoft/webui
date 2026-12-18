// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Route chain building & reconciliation — builds the active route chain
 * from SSR'd DOM elements and diffs old/new chains to find the first
 * changed level for efficient partial re-rendering.
 */

import {
  ROUTE_SELECTOR,
  activateRoute,
  mountedRouteComponent,
  renderRoot,
  createRouteStub,
  setRouteMeta,
} from './route-element.js';
import type { RouteChainEntry } from './cache.js';

/**
 * Build the initial route chain from SSR data.
 *
 * Reads the `window.__webui.chain` array loaded from `#webui-data`.
 * Each entry already contains the resolved `component`, `path`, `params`, etc.
 */
export function buildChainFromSSR(): RouteChainEntry[] {
  const meta = window.__webui;
  if (meta?.chain && Array.isArray(meta.chain)) {
    return hydrateChainFromJSON(meta.chain as RouteChainEntry[]);
  }
  return [];
}

function collectRouteElementsByIndex(): Map<number, HTMLElement> {
  // Collect all indexed route elements, piercing shadow roots.
  // With Declarative Shadow DOM, route elements are nested inside shadow
  // boundaries so document.querySelectorAll alone can't find them.
  const riMap = new Map<number, HTMLElement>();
  function collectRi(root: Document | ShadowRoot): void {
    for (const el of root.querySelectorAll<HTMLElement>('[data-ri]')) {
      const ri = parseInt(el.getAttribute('data-ri')!, 10);
      if (!isNaN(ri)) riMap.set(ri, el);
    }
    for (const el of root.querySelectorAll<HTMLElement>('*')) {
      if (el.shadowRoot) collectRi(el.shadowRoot);
    }
  }
  collectRi(document);
  return riMap;
}

function bindChainEntryElement(entry: RouteChainEntry, el: HTMLElement): void {
  entry.el = el;
  activateRoute(el, entry.params);
  setRouteMeta(el, {
    allowedQuery: entry.allowedQuery,
    keepAlive: entry.keepAlive ?? false,
  });
}

/**
 * Hydrate a chain parsed from the server-emitted JSON.
 * Uses `data-ri` attributes for O(1) element binding.
 */
function hydrateChainFromJSON(entries: RouteChainEntry[]): RouteChainEntry[] {
  const riMap = collectRouteElementsByIndex();
  const chain: RouteChainEntry[] = [];

  for (let i = 0; i < entries.length; i++) {
    const entry = entries[i];
    entry.params = entry.params ?? {};
    entry.component = entry.component ?? '';
    entry.path = entry.path ?? '';

    const el = riMap.get(i);
    if (el) bindChainEntryElement(entry, el);
    chain.push(entry);
  }
  return chain;
}

/**
 * Bind any route chain entries whose `<webui-route data-ri="i">` elements had
 * not yet been parsed when the first streaming checkpoint delivered `chain`.
 */
export function rebindMissingChainElements(chain: RouteChainEntry[]): boolean {
  let missing = false;
  for (let i = 0; i < chain.length; i++) {
    if (!chain[i].el) {
      missing = true;
      break;
    }
  }
  if (!missing) return false;
  const riMap = collectRouteElementsByIndex();
  let boundAny = false;
  for (let i = 0; i < chain.length; i++) {
    const entry = chain[i];
    if (entry.el) continue;
    const el = riMap.get(i);
    if (el) {
      bindChainEntryElement(entry, el);
      boundAny = true;
    }
  }
  return boundAny;
}

/**
 * Compare old and new chains to find the first level that differs.
 * Returns the index of the first changed level.
 */
export function findChangeLevel(
  oldChain: RouteChainEntry[],
  newChain: RouteChainEntry[],
): number {
  const len = Math.min(oldChain.length, newChain.length);
  for (let i = 0; i < len; i++) {
    if (
      !sameRouteDeclaration(oldChain[i], newChain[i]) ||
      !paramsEqual(oldChain[i].params, newChain[i].params)
    ) {
      return i;
    }
  }
  // If chains differ in length, change starts at the shorter length
  return len;
}

/**
 * Whether two chain entries represent the same authored route declaration.
 * Bound params are intentionally excluded because one declaration owns all of
 * its parameterized instances.
 */
export function sameRouteDeclaration(
  a: Pick<RouteChainEntry, 'component' | 'path'>,
  b: Pick<RouteChainEntry, 'component' | 'path'>,
): boolean {
  return a.component === b.component && a.path === b.path;
}

function findRouteElement(
  elements: ArrayLike<Element>,
  entry: RouteChainEntry,
): HTMLElement | null {
  for (let i = 0; i < elements.length; i++) {
    const child = elements[i];
    if (
      child.tagName === 'WEBUI-ROUTE' &&
      child.getAttribute('component') === entry.component &&
      child.getAttribute('path') === entry.path
    ) {
      return child as HTMLElement;
    }
  }
  return null;
}

/**
 * Find or create a `<webui-route>` DOM element for a chain entry.
 * For top-level routes, searches direct children of `<body>`.
 * For nested routes, searches the parent component's render root
 * (shadow root or light DOM).
 */
export function findOrCreateRouteElement(
  parent: RouteChainEntry | null,
  entry: RouteChainEntry,
): HTMLElement {
  // For top-level routes, search direct children of body
  if (!parent) {
    const routeEl = findRouteElement(document.body.children, entry);
    if (routeEl) return routeEl;
    const el = createRouteStub(entry);
    document.body.appendChild(el);
    return el;
  }

  // For nested routes, search in parent component's render root
  if (parent.el) {
    const compEl = parent.compEl ?? mountedRouteComponent(parent.el, parent.component);
    if (compEl) {
      const root = renderRoot(compEl);
      const allRoutes = root.querySelectorAll(ROUTE_SELECTOR);

      const routeEl = findRouteElement(allRoutes, entry);
      if (routeEl) return routeEl;
      // Not found — create stub and place in the correct container
      const stub = createRouteStub(entry);

      // Strategy 1: use the parent container of existing sibling routes.
      if (allRoutes.length > 0) {
        const container = allRoutes[allRoutes.length - 1].parentElement;
        if (container) {
          container.appendChild(stub);
          return stub;
        }
      }

      // Strategy 2: insert after the <outlet> marker (f-template components)
      const outletMarker = root.querySelector('outlet');
      if (outletMarker?.parentElement) {
        outletMarker.parentElement.insertBefore(stub, outletMarker.nextSibling);
        return stub;
      }

      // Strategy 3: fallback — append to render root
      root.appendChild(stub);
      return stub;
    }
  }

  // Fallback: create and append to body
  const el = createRouteStub(entry);
  document.body.appendChild(el);
  return el;
}

/** Compare two param objects for equality. */
export function paramsEqual(
  a: Record<string, string>,
  b: Record<string, string>,
): boolean {
  const aKeys = Object.keys(a);
  if (aKeys.length !== Object.keys(b).length) return false;
  for (let i = 0; i < aKeys.length; i++) {
    if (a[aKeys[i]] !== b[aKeys[i]]) return false;
  }
  return true;
}
