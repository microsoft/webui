// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { fail } from './fail.js';
import {
  ensureStyleCatalogBridge,
  isPendingInline,
} from './element/style-catalog.js';
import { streamingHooks } from './streaming-hooks.js';
import { MAX_MARKER_SCAN_NODES } from './streaming-dom.js';
import type { HydrationRange } from './streaming-dom.js';
import type { StreamedComponentStyles } from './streaming-protocol.js';
import type { ComponentStyles } from './element/style-catalog.js';

function resolveInlineStyles(
  resources: Record<string, { kind: string; css?: string | null }>,
  range?: HydrationRange,
): void {
  const keys = Object.keys(resources);
  let pending = 0;
  for (const id of keys) if (isPendingInline(resources[id])) pending++;
  if (!pending) return;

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
        if (isPendingInline(r)) {
          (r as { css: string | null }).css = el.textContent ?? '';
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
        keys.filter((id) => isPendingInline(resources[id])).join(', ')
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
