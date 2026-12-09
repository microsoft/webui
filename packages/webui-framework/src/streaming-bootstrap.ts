// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { registerTemplateData } from './template-registry.js';
import { registerComponentStyleCatalog } from './element/style-catalog.js';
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
  for (const id of Object.keys(resources)) {
    const resource = resources[id];
    if (resource?.kind === 'style' && resource.css === null) pending++;
  }
  if (pending === 0) return;

  const stack: Element[] = [];
  let cursor = range?.start?.nextSibling ?? null;
  const end = range?.end ?? null;
  while (cursor && cursor !== end) {
    if (cursor.nodeType === 1) stack.push(cursor as Element);
    cursor = cursor.nextSibling;
  }

  let visited = 0;
  let exhausted = false;
  while (stack.length > 0 && pending > 0) {
    if (++visited > MAX_MARKER_SCAN_NODES) {
      exhausted = true;
      break;
    }
    const el = stack.pop()!;
    if (el.tagName === 'STYLE' && el.getAttribute('data-ws-style') !== null) {
      const id = el.getAttribute('data-webui-resource');
      if (id !== null) {
        const resource = resources[id];
        if (resource?.kind === 'style' && resource.css === null) {
          resource.css = el.textContent ?? '';
          el.removeAttribute('data-ws-style');
          pending--;
          if (pending === 0) break;
        }
      }
    }
    for (let child = el.firstElementChild; child; child = child.nextElementSibling) {
      stack.push(child);
    }
    const shadow = el.shadowRoot;
    if (shadow) {
      for (let child = shadow.firstElementChild; child; child = child.nextElementSibling) {
        stack.push(child);
      }
    }
  }

  if (pending > 0) {
    if (exhausted) {
      throw new Error(
        `[WebUI] Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes.`,
      );
    }
    const missing = Object.keys(resources)
      .filter((id) => resources[id]?.kind === 'style' && resources[id]?.css === null);
    throw new Error(
      `[WebUI] Missing inline component stylesheet in streaming checkpoint: ${missing.join(', ')}`,
    );
  }
}
