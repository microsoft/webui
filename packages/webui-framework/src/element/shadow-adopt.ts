// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shadow-DOM constructable-stylesheet adoption helpers used by `linkStyles` and
 * `inlineStyles`, kept out of `styles.ts` so Light-DOM-only (`lightLinkStyles`)
 * and CSS-Module-only (`moduleStyles`) bundles tree-shake it completely.
 */

import { adoptPreparedSheets } from './sheet-adopt.js';
import type { ComponentStyleResource, DocumentCatalog } from './style-catalog.js';
import {
  hasCompactId,
  markClosureComplete,
  markResourceInstalled,
  targetStates,
  type TargetStyleState,
} from './style-common.js';

/** Adopt a single-strategy closure of already-promoted constructable sheets. */
export function adoptClosure(
  target: ShadowRoot,
  catalog: DocumentCatalog,
  closure: readonly string[],
  state: TargetStyleState,
  flags: number,
  getSheet: (id: string, resource: ComponentStyleResource, owner: Document) => CSSStyleSheet | undefined,
): boolean {
  const owner = target.ownerDocument;
  let ids: string[] | undefined;
  let sheets: CSSStyleSheet[] | undefined;
  let covered: Set<string> | undefined;
  for (const id of closure) {
    if (hasCompactId(state.i, id) || covered?.has(id)) continue;
    const r = catalog.resources.get(id);
    if (!r) continue;
    const sheet = getSheet(id, r, owner);
    if (!sheet) return false;
    (sheets ??= []).push(sheet);
    (ids ??= []).push(id);
    r.members?.forEach(m => (covered ??= new Set()).add(m));
  }
  if (!ids || !adoptPreparedSheets(target, sheets!, flags)) return false;
  for (const id of ids) markResourceInstalled(state, id, catalog.resources.get(id));
  return true;
}

/** Record a fresh single-resource ShadowRoot installation. */
export function commitFreshShadow(
  rootId: string,
  target: ShadowRoot,
  id: string,
  resource: ComponentStyleResource,
  force?: unknown,
): true {
  if (rootId === id && !resource.members && !force) {
    targetStates.set(target, rootId);
  } else {
    const state: TargetStyleState = {};
    markResourceInstalled(state, id, resource);
    targetStates.set(target, state);
    markClosureComplete(state, rootId);
  }
  return true;
}
