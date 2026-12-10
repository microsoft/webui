// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { registerTemplateData } from './template-registry.js';
import { fail, registerComponentStyleCatalog } from './element/style-catalog.js';
import { MAX_MARKER_SCAN_NODES } from './streaming-dom.js';
import { mergeInventoryBits } from './inventory-bits.js';
import type { HydrationRange } from './streaming-dom.js';
import type {
  BoundaryBootstrap,
  SpanCompletionPayload,
} from './streaming-protocol.js';

/** Register template data and merge response-scoped checkpoint metadata. */
export function applyBoundaryBootstrap(
  bootstrap: BoundaryBootstrap | SpanCompletionPayload,
  range?: HydrationRange,
): void {
  const buildId = bootstrap.buildId;
  const expected = window.__webui?.buildId;
  if (buildId !== undefined && (
    typeof buildId !== 'string' || buildId.length === 0 ||
    (expected !== undefined && expected !== buildId)
  )) {
    throw new Error('[WebUI] Resources use a different document build. Reload the document.');
  }
  const styles = bootstrap.componentStyles;
  if (styles?.strategy === 'style' && styles.resources) {
    resolveInlineStyles(styles.resources, range);
  }
  registerComponentStyleCatalog(styles);
  if (bootstrap.templates) registerTemplateData(bootstrap.templates);

  const runtime = window.__webui ??= {};
  for (const key of Object.keys(bootstrap)) {
    // Templates are merged by registerTemplateData; boundary state remains
    // ephemeral and is handed directly to roots by the activation walk.
    if (
      key === 'templates' ||
      key === 'state' ||
      key === 'stateRef' ||
      key === 'stateDelta' ||
      key === 'componentStyles' ||
      key === 'declarationId' ||
      key === 'enclosingSpanInstanceId'
    ) continue;
    if (key === 'inventory' || key === 'styleInventory') {
      const current = runtime[key];
      runtime[key] = mergeInventoryBits(typeof current === 'string' ? current : '', bootstrap[key] ?? '');
      continue;
    }
    if (key === 'css' || key === 'styles') {
      appendUniqueStrings(runtime, key, bootstrap[key]);
      continue;
    }
    if (key === 'virtualSeeds') {
      const incoming = (bootstrap as Record<string, unknown>)[key];
      if (Array.isArray(incoming) && incoming.length > 0) {
        const cur = (runtime as Record<string, unknown>)[key];
        if (Array.isArray(cur)) {
          for (let i = 0; i < incoming.length; i++) {
            const seed = incoming[i] as { id?: unknown } | undefined;
            const idx = cur.findIndex((s: { id?: unknown } | undefined) => s?.id === seed?.id);
            if (idx >= 0) cur[idx] = seed;
            else cur.push(seed);
          }
        } else (runtime as Record<string, unknown>)[key] = incoming.slice();
      }
      continue;
    }
    runtime[key] = bootstrap[key];
  }
}

/** Append the entries of one checkpoint's CSS or style delta not seen yet. */
function appendUniqueStrings(
  target: NonNullable<Window['__webui']>,
  key: 'css' | 'styles',
  delta: string[] | undefined,
): void {
  if (!delta) return;
  const existing = target[key];
  const cumulative = Array.isArray(existing) ? (existing as string[]) : (target[key] = []);
  for (let i = 0; i < delta.length; i++) {
    if (!cumulative.includes(delta[i])) cumulative.push(delta[i]);
  }
}

/**
 * Fill `{ kind: "style", css: null }` resources in a streaming checkpoint from
 * inline `<style data-ws-style>` elements rendered inside its range.
 *
 * Uses element-only traversal (`firstElementChild`/`nextElementSibling` plus
 * open Shadow DOM roots) to skip text and comment markers.
 */
function resolveInlineStyles(
  resources: Record<string, { kind: string; css?: string | null }>,
  range?: HydrationRange,
): void {
  let pending = 0;
  for (const id in resources) {
    if (!Object.hasOwn(resources, id)) continue;
    const resource = resources[id];
    if (resource?.kind === 'style' && resource.css === null) pending++;
  }
  if (pending === 0) return;

  // Incremental forward DFS with O(depth) stack: avoids seeding all range
  // siblings up front and stops as soon as every pending resource is resolved.
  let cursor: Node | null = range?.start?.nextSibling ?? null;
  const end = range?.end ?? null;
  const stack: Element[] = [];
  let visited = 0;

  while (pending > 0) {
    let el = stack.pop();
    if (!el) {
      while (cursor && cursor !== end && cursor.nodeType !== 1) cursor = cursor.nextSibling;
      if (!cursor || cursor === end) break;
      el = cursor as Element;
      cursor = cursor.nextSibling;
    } else if (el.nextElementSibling) {
      stack.push(el.nextElementSibling);
    }

    if (++visited > MAX_MARKER_SCAN_NODES) {
      fail(`Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes.`);
    }

    if (el.tagName === 'STYLE') {
      if (el.getAttribute('data-ws-style') !== null) {
        const id = el.getAttribute('data-webui-resource');
        const resource = id !== null ? resources[id] : undefined;
        if (resource?.kind === 'style' && resource.css === null) {
          resource.css = el.textContent ?? '';
          el.removeAttribute('data-ws-style');
          pending--;
        }
      }
    } else {
      if (el.firstElementChild) stack.push(el.firstElementChild);
      const shadowChild = el.shadowRoot?.firstElementChild;
      if (shadowChild) stack.push(shadowChild);
    }
  }

  if (pending > 0) {
    const missing = Object.keys(resources)
      .filter((id) => resources[id]?.kind === 'style' && resources[id]?.css === null);
    fail(`Missing inline component stylesheet in streaming checkpoint: ${missing.join(', ')}`);
  }
}
