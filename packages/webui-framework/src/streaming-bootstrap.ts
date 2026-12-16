// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { mergeInventoryBits, registerTemplateData } from './template-registry.js';
import { fail } from './fail.js';
import { styleCatalogBridge } from './element/style-catalog-contract.js';
import { streamingHooks } from './streaming-hooks.js';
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

const isEmptyObj = (v: unknown): boolean => {
  if (!isPlainObject(v)) return false;
  for (const k in v) if (Object.hasOwn(v, k)) return false;
  return true;
};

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
        : 'Build mismatch.',
    );
  }

  const styles = bootstrap.componentStyles;
  if (styles === undefined) {
    fail(
      typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? 'componentStyles is required.'
        : 'Missing styles.',
    );
  }
  if (streamingHooks.y) {
    streamingHooks.y(styles, range);
  } else if (isPlainObject(styles) && styles.strategy === 'style' && isPlainObject(styles.resources)) {
    for (const id in styles.resources) {
      if ((styles.resources as Record<string, { css?: unknown }>)[id]?.css === null) {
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
      && (styles.strategy === 'link' || styles.strategy === 'style' || styles.strategy === 'module')
      && isEmptyObj(styles.resources)
      && isEmptyObj(styles.closures)
      ? undefined
      : styles,
  );

  const runtime = window.__webui ??= {};
  for (const key in bootstrap) {
    if (!Object.hasOwn(bootstrap, key) || SKIP_BOOTSTRAP_KEYS.has(key)) continue;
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
          if (i >= 0) cur[i] = s;
          else cur.push(s);
        }
      } else runtime[key] = val.slice();
    } else {
      runtime[key] = val;
    }
  }
}
