// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { registerTemplateData } from './template-registry.js';
import { fail } from './fail.js';
import { streamingHooks } from './streaming-hooks.js';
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
    fail('Resources use a different document build. Reload the document.');
  }
  const styles = bootstrap.componentStyles;
  if (styles === undefined) fail('componentStyles is required.');
  streamingHooks.styles?.(styles, range);
  registerTemplateData(bootstrap.templates ?? {}, styles);

  const runtime = window.__webui ??= {};
  for (const key of Object.keys(bootstrap)) {
    if (SKIP_BOOTSTRAP_KEYS.has(key)) continue;
    const val = (bootstrap as Record<string, unknown>)[key];
    if (key === 'inventory' || key === 'styleInventory') {
      runtime[key] = mergeInventoryBits(typeof runtime[key] === 'string' ? runtime[key] as string : '', (val as string) ?? '');
    } else if (key === 'css' || key === 'styles') {
      if (Array.isArray(val)) {
        const list = Array.isArray(runtime[key]) ? (runtime[key] as string[]) : (runtime[key] = []);
        for (const item of val) if (!list.includes(item)) list.push(item);
      }
    } else if (key === 'virtualSeeds') {
      if (Array.isArray(val) && val.length > 0) {
        const cur = runtime[key];
        if (Array.isArray(cur)) {
          for (const seed of val as Array<{ id?: unknown } | undefined>) {
            const idx = cur.findIndex((s: { id?: unknown } | undefined) => s?.id === seed?.id);
            if (idx >= 0) cur[idx] = seed;
            else cur.push(seed);
          }
        } else runtime[key] = val.slice();
      }
    } else {
      runtime[key] = val;
    }
  }
}
