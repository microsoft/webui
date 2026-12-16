// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { registerTemplateData } from './template-registry.js';
import { fail } from './fail.js';
import { isPendingInline, styleCatalogBridge } from './element/style-catalog-contract.js';
import { streamingHooks } from './streaming-hooks.js';
import { mergeInventoryBits } from './inventory-bits.js';
import type { HydrationRange } from './streaming-dom.js';
import {
  isPlainObject,
  type BoundaryBootstrap,
  type SpanCompletionPayload,
} from './streaming-protocol.js';

declare const __WEBUI_DEV__: boolean;

const SKIP_BOOTSTRAP_KEYS = new Set(
  'templates,state,stateRef,stateDelta,componentStyles,declarationId,enclosingSpanInstanceId'.split(','),
);

const isEmptyObj = (v: unknown): boolean => isPlainObject(v) && !Object.keys(v).length;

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
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'Resources use a different document build. Reload the document.'
        : 'buildId',
    );
  }
  const styles = bootstrap.componentStyles;
  if (styles === undefined) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'componentStyles is required.'
        : 'styles',
    );
  }
  if (streamingHooks.y) {
    streamingHooks.y(styles, range);
  } else if (isPlainObject(styles) && isPlainObject(styles.resources)) {
    const res = styles.resources as Record<string, { kind: string; css?: string | null }>;
    const keys = Object.keys(res);
    for (let i = 0; i < keys.length; i++) {
      if (isPendingInline(res[keys[i]])) {
        fail(
          typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? "Pass { styles: streamingStyles } from '@microsoft/webui-framework/streaming/styles.js' to startStreaming()."
            : 'streamingStyles required.',
        );
      }
    }
  }
  registerTemplateData(
    bootstrap.templates ?? {},
    !styleCatalogBridge
      && isPlainObject(styles)
      && styles.version === 1
      && ['link', 'style', 'module'].includes(styles.strategy as string)
      && isEmptyObj(styles.resources)
      && isEmptyObj(styles.closures)
      ? undefined
      : styles,
  );

  const runtime = window.__webui ??= {};
  for (const key of Object.keys(bootstrap)) {
    if (SKIP_BOOTSTRAP_KEYS.has(key)) continue;
    const val = (bootstrap as Record<string, unknown>)[key];
    const cur = runtime[key];
    if (key === 'inventory' || key === 'styleInventory') {
      runtime[key] = mergeInventoryBits(typeof cur === 'string' ? cur : '', (val as string) ?? '');
    } else if (key === 'css' || key === 'styles') {
      if (Array.isArray(val)) {
        const list = Array.isArray(cur) ? (cur as string[]) : (runtime[key] = []);
        for (const item of val) if (!list.includes(item)) list.push(item);
      }
    } else if (key === 'virtualSeeds' && Array.isArray(val) && val.length) {
      if (Array.isArray(cur)) {
        for (const s of val as Array<{ id?: unknown } | undefined>) {
          const sid = s?.id;
          const lid = (cur.at(-1) as { id?: unknown } | undefined)?.id;
          const i = typeof sid === 'number' && typeof lid === 'number' && sid > lid
            ? -1 : cur.findIndex((x: { id?: unknown } | undefined) => x?.id === sid);
          if (i < 0) cur.push(s);
          else cur[i] = s;
        }
      } else runtime[key] = val.slice();
    } else {
      runtime[key] = val;
    }
  }
}
