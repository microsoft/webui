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

const SKIP_BOOTSTRAP_KEYS = new Set([
  'templates',
  'state',
  'stateRef',
  'stateDelta',
  'componentStyles',
  'declarationId',
  'enclosingSpanInstanceId',
]);

/** Register template data and merge response-scoped checkpoint metadata. */
export function applyBoundaryBootstrap(
  bootstrap: BoundaryBootstrap | SpanCompletionPayload,
  range?: HydrationRange,
): void {
  const buildId = bootstrap.buildId;
  const expected = window.__webui?.buildId;
  if (buildId !== undefined && (
    typeof buildId !== 'string' || !buildId ||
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
    if (SKIP_BOOTSTRAP_KEYS.has(key)) continue;
    const val = (bootstrap as Record<string, unknown>)[key];
    if (key === 'inventory' || key === 'styleInventory') {
      const cur = runtime[key];
      runtime[key] = mergeInventoryBits(typeof cur === 'string' ? cur : '', (val as string) ?? '');
    } else if (key === 'css' || key === 'styles') {
      if (Array.isArray(val)) {
        const list = Array.isArray(runtime[key]) ? (runtime[key] as string[]) : (runtime[key] = []);
        for (const item of val) if (!list.includes(item)) list.push(item);
      }
    } else if (key === 'virtualSeeds') {
      if (Array.isArray(val) && val.length > 0) {
        const cur = (runtime as Record<string, unknown>)[key];
        if (Array.isArray(cur)) {
          for (const seed of val as Array<{ id?: unknown } | undefined>) {
            const idx = cur.findIndex((s: { id?: unknown } | undefined) => s?.id === seed?.id);
            if (idx >= 0) cur[idx] = seed;
            else cur.push(seed);
          }
        } else (runtime as Record<string, unknown>)[key] = val.slice();
      }
    } else {
      runtime[key] = val;
    }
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
  const isPending = (r: { kind: string; css?: string | null } | undefined): boolean =>
    r?.kind === 'style' && r.css === null;
  const keys = Object.keys(resources);
  let pending = 0;
  for (const id of keys) if (isPending(resources[id])) pending++;
  if (pending === 0) return;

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
      if (el.hasAttribute('data-ws-style')) {
        const r = resources[el.getAttribute('data-webui-resource') ?? ''];
        if (isPending(r)) {
          r.css = el.textContent ?? '';
          el.removeAttribute('data-ws-style');
          pending--;
        }
      }
    } else {
      if (el.firstElementChild) stack.push(el.firstElementChild);
      if (el.shadowRoot?.firstElementChild) stack.push(el.shadowRoot.firstElementChild);
    }
  }

  if (pending > 0) {
    fail(
      `Missing inline component stylesheet in streaming checkpoint: ${
        keys.filter((id) => isPending(resources[id])).join(', ')
      }`,
    );
  }
}
