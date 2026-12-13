// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from './fail.js';
import {
  ensureStyleCatalogBridge,
  isPendingInline,
} from './element/style-catalog.js';
import { streamingHooks } from './streaming-hooks.js';
import {
  MAX_MARKER_SCAN_NODES,
  nextWithinRoot,
} from './streaming-dom.js';
import type { HydrationRange } from './streaming-dom.js';
import type { StreamedComponentStyles } from './streaming-protocol.js';
import type { ComponentStyles } from './element/style-catalog.js';

function resolveInlineStyles(
  resources: Record<string, { kind: string; css?: string | null }>,
  range?: HydrationRange,
): void {
  let pending = 0;
  for (const id in resources) {
    if (Object.hasOwn(resources, id) && isPendingInline(resources[id])) pending++;
  }
  if (!pending) return;

  const root = range?.start?.parentNode;
  const end = range?.end ?? null;
  if (root) {
    let visited = 0;
    for (
      let node: Node | null = range!.start!.nextSibling;
      pending > 0 && node && node !== end;
      node = nextWithinRoot(node, root)
    ) {
      if (node.nodeType !== 1) continue;
      if (++visited > MAX_MARKER_SCAN_NODES) {
        fail(`Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes.`);
      }
      const el = node as Element;
      if (el.tagName === 'STYLE' && el.hasAttribute('data-ws-style')) {
        const r = resources[el.getAttribute('data-webui-resource') ?? ''];
        if (isPendingInline(r)) {
          (r as { css: string | null }).css = el.textContent ?? '';
          el.removeAttribute('data-ws-style');
          pending--;
        }
      }
    }
  }

  if (pending > 0) {
    fail(
      `Missing inline component stylesheet in streaming checkpoint: ${
        Object.keys(resources).filter((id) => isPendingInline(resources[id])).join(', ')
      }`,
    );
  }
}

/**
 * Opt-in installer for streaming inline `<style data-ws-style>` resolution and
 * eager component style-catalog registration.
 *
 * Pass to `startStreaming({ styles: streamingStyles })` for `--css style`
 * builds or Shadow DOM builds whose checkpoints carry component style catalogs.
 */
export function streamingStyles(): void {
  ensureStyleCatalogBridge();
  streamingHooks.styles = (
    styles: StreamedComponentStyles | ComponentStyles,
    range?: HydrationRange,
  ): void => {
    if (styles?.strategy === 'style' && styles.resources) {
      resolveInlineStyles(
        styles.resources as Record<string, { kind: string; css?: string | null }>,
        range,
      );
    }
  };
}
