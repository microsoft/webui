// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from './fail.js';
import {
  ensureStyleCatalogBridge,
  existingCatalogFor,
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

declare const __WEBUI_DEV__: boolean;

/**
 * Opt-in installer for streaming inline `<style data-ws-style>` resolution and
 * eager component style-catalog registration.
 *
 * Pass to `startStreaming({ styles: streamingStyles })` for `--css style`
 * builds or Shadow DOM builds whose checkpoints carry component style catalogs.
 */
export function streamingStyles(): void {
  ensureStyleCatalogBridge();
  streamingHooks.y = (
    styles: StreamedComponentStyles | ComponentStyles,
    range?: HydrationRange,
  ): void => {
    const resources = styles?.resources as Record<string, { kind: string; css?: string | null }> | undefined;
    if (!resources) return;
    const keys = Object.keys(resources);
    const cat = existingCatalogFor(range?.[0]?.ownerDocument ?? document);
    let pending = 0;
    for (const id of keys) {
      const r = resources[id];
      if (!isPendingInline(r)) continue;
      const reg = cat?.resources.get(id);
      if (reg?.kind === 'style' && typeof reg.css === 'string') (r as { css: string | null }).css = reg.css;
      else pending++;
    }
    if (!pending) return;

    const root = range?.[0].parentNode;
    if (root) {
      const end = range[1];
      for (
        let visited = 0, node: Node | null = range[0].nextSibling;
        pending && node && node !== end;
        node = nextWithinRoot(node, root)
      ) {
        if (node.nodeType !== 1) continue;
        if (++visited > MAX_MARKER_SCAN_NODES) {
          fail(
            typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
              ? `Inline component stylesheet scan exceeded ${MAX_MARKER_SCAN_NODES} nodes.`
              : 'limit',
          );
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

    if (pending) {
      fail(`Missing inline component stylesheet in streaming checkpoint: ${keys.filter(id => isPendingInline(resources[id])).join(', ')}`);
    }
  };
}
