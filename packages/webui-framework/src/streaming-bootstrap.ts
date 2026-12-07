// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { registerTemplateData } from './template-registry.js';
import { registerComponentStyleCatalog } from './element/style-catalog.js';
import { MAX_MARKER_SCAN_NODES, nextWithinRoot } from './streaming-dom.js';
import { mergeInventoryBits } from './inventory-bits.js';
import type { HydrationRange } from './streaming-dom.js';
import type {
  BoundaryBootstrap,
  SpanCompletionPayload,
  StreamedComponentStyles,
} from './streaming-protocol.js';

function needsInlineSource(resource: StreamedComponentStyles['resources'][string] | undefined):
  resource is Extract<StreamedComponentStyles['resources'][string], { kind: 'style' }> {
  return resource?.kind === 'style' && resource.css === null;
}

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

// Read each promised source only once, before template registration can
// activate arbitrary roots. Stop at the last source or the range end.
function resolveInlineStyles(
  resources: StreamedComponentStyles['resources'],
  range: HydrationRange | undefined,
): void {
  let missing = 0;
  const ids = Object.keys(resources);
  for (const id of ids) {
    if (needsInlineSource(resources[id])) missing++;
  }
  if (!missing) return;

  const root = range?.start?.parentNode;
  const end = range?.end;
  if (root && end) {
    let node: Node | null | undefined = range.start?.nextSibling;
    for (let visited = 0; node && node !== end && visited < MAX_MARKER_SCAN_NODES; visited++) {
      if (node.nodeName === 'STYLE') {
        const source = node as HTMLStyleElement;
        if (source.hasAttribute('data-ws-style')) {
          const resource = resources[source.getAttribute('data-webui-resource') ?? ''];
          if (needsInlineSource(resource)) {
            const css = source.textContent;
            if (css) {
              resource.css = css;
              source.removeAttribute('data-ws-style');
              if (--missing === 0) return;
            }
          }
        }
      }
      node = nextWithinRoot(node, root);
    }
    if (node && node !== end) {
      throw new Error(`[WebUI] Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes in streaming checkpoint`);
    }
  }
  const unresolved = ids.filter(id => needsInlineSource(resources[id]));
  throw new Error(`[WebUI] Missing inline component stylesheet in streaming checkpoint: ${unresolved.join(', ')}`);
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
