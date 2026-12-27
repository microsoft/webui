// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Inline `<style>` component stylesheet strategy.
 *
 * Supports SSR inline-style deduplication (harvesting `<style data-webui-resource>`
 * elements into the document catalog) and single-parse promotion into shared
 * per-Document constructable `CSSStyleSheet`s for Shadow roots — with zero
 * dependency on Link promotion (`link-styles.ts`) or CSS Modules (`module-styles.ts`).
 */

import {
  adoptPreparedSheets,
  COMPONENT_LAZY_OWNER,
  COMPONENT_LINKS_EAGER,
  supportsConstructableStylesheets,
} from './sheet-adopt.js';
import { adoptClosure, commitFreshShadow } from './shadow-adopt.js';
import {
  existingCatalogFor,
  fail,
  resolveInlineStyle,
  setInlineStyleHarvester,
  type ComponentStyleResource,
  type DocumentCatalog,
} from './style-catalog.js';
import {
  createNonced,
  insertMarker,
  isDocument,
  markerScope,
  owningDocument,
  type StyleTarget,
} from './style-common.js';
import { enableInlineStyleEngine } from './styles.js';

declare const __WEBUI_DEV__: boolean;

export type InlineStyleResource = Extract<ComponentStyleResource, { kind: 'style' }>;

/**
 * Scan element subtrees for SSR `<style data-webui-resource>` elements and
 * populate pending `css: null` catalog entries. Roots are popped in LIFO
 * order, so `[body, head]` scans `<head>` first and stops early when `target`
 * resolves without traversing `<body>`.
 */
export function harvestInlineStyles(
  roots: Document | ArrayLike<Node | null>,
  catalog: DocumentCatalog,
  target?: { css: string | null },
): void {
  if (!catalog.p) return;
  const list = isDocument(roots as StyleTarget)
    ? [(roots as Document).body, (roots as Document).head]
    : roots as ArrayLike<Node | null>;
  const stack: ParentNode[] = [];
  for (let i = 0; i < list.length; i++) {
    const r = list[i];
    if (r?.nodeType === 1) stack.push(r as Element);
  }
  for (
    let node: ParentNode | undefined;
    catalog.p && (!target || target.css === null) && (node = stack.pop());
  ) {
    const el = node as Element;
    if (el.localName === 'style') {
      const id = el.getAttribute('data-webui-resource');
      if (id !== null && el.getAttribute('data-webui-strategy') === 'style') {
        resolveInlineStyle(catalog, id, el.textContent ?? '');
      }
    } else {
      for (let c = node.firstElementChild; c; c = c.nextElementSibling) stack.push(c);
      if (el.shadowRoot) stack.push(el.shadowRoot);
    }
  }
}

/**
 * Capture any unresolved inline SSR `<style>` sources inside a subtree before
 * conditional/repeat, route, or reconnect teardown removes it from the document.
 */
export function captureInlineStylesBeforeRemove(nodes: ArrayLike<Node>): void {
  const first = nodes[0];
  if (!first || first.isConnected === false) return;
  const catalog = existingCatalogFor(owningDocument(first as StyleTarget));
  if (catalog) harvestInlineStyles(nodes, catalog);
}

export function resolveStyleCss(
  catalog: DocumentCatalog,
  id: string,
  resource: InlineStyleResource,
  owner: Document,
): string {
  if (resource.css === null) {
    harvestInlineStyles(owner, catalog, resource);
    if (resource.p !== undefined) resolveInlineStyle(catalog, id, resource.p);
  }
  return resource.css ?? fail(
    typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
      ? `Missing component style resource "${id}".`
      : 'Missing.',
  );
}

/** Promote an inline style resource once into a per-Document shared CSSStyleSheet. */
export function promoteInlineStyle(
  catalog: DocumentCatalog,
  id: string,
  resource: InlineStyleResource,
  owner: Document,
  flags: number,
): CSSStyleSheet | undefined {
  if (flags & (COMPONENT_LINKS_EAGER | COMPONENT_LAZY_OWNER)) return;
  if (resource.sheet !== undefined) return resource.sheet || undefined;
  if (!supportsConstructableStylesheets()) return;
  const css = resolveStyleCss(catalog, id, resource, owner);
  if (!/@(?:import\b|[a-z]*\\)/i.test(css)) {
    try {
      const sheet = new ((owner.defaultView as typeof globalThis | null)?.CSSStyleSheet ?? CSSStyleSheet)();
      sheet.replaceSync(css);
      return (resource.sheet = sheet);
    } catch {
      // Fall through to mark unpromotable and keep the <style> fallback.
    }
  }
  resource.sheet = false;
}

export function appendStyleResource(
  target: StyleTarget,
  catalog: DocumentCatalog,
  id: string,
  resource: InlineStyleResource,
  before: Element | null = null,
): Element {
  const document = owningDocument(target);
  const style = createNonced(document, 'style');
  style.textContent = resolveStyleCss(catalog, id, resource, document);
  return insertMarker(markerScope(target), style, id, 'style', before);
}

/** Install only the inline `<style>` component stylesheet engine. */
export function installInlineStylesRuntime(): void {
  const runtime = enableInlineStyleEngine([
    appendStyleResource,
    (rootId, target, flags, catalog, id) => {
      const r = catalog.resources.get(id);
      if (r?.kind !== 'style') return false;
      const sheet = promoteInlineStyle(catalog, id, r, target.ownerDocument, flags);
      if (!sheet || !adoptPreparedSheets(target, [sheet], flags)) appendStyleResource(target, catalog, id, r);
      return commitFreshShadow(rootId, target, id, r);
    },
    (target, catalog, closure, state, flags) =>
      adoptClosure(target, catalog, closure, state, flags, (id, r, owner) =>
        r.kind === 'style' ? promoteInlineStyle(catalog, id, r, owner, flags) : undefined),
  ]);
  runtime.cb = captureInlineStylesBeforeRemove;
  if (typeof window < 'u' && typeof window.addEventListener === 'function') {
    window.__webuiCaptureStyles = captureInlineStylesBeforeRemove;
  }
  setInlineStyleHarvester(harvestInlineStyles);
}
