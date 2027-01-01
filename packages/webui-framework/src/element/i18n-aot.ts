// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Internal AOT runtime helpers for compiled localized templates.
 *
 * Re-exported via `@microsoft/webui-framework/aot-runtime.js` and completely
 * tree-shaken out of non-localized applications.
 */

import { _el, evictTplBox } from './dom.js';
import { setI18nBoxHooks } from './i18n-contract.js';
import { fail } from '../fail.js';
import {
  formatDynamicMessage,
  getI18nScope,
  getStaticMessage,
  missingPackError,
  prepareI18n,
  runWithInitBox,
  type I18nScope,
} from '../i18n-core.js';
import type { AotHtmlBox } from './aot-types.js';

export type { I18nScope };

let boxHooksConnected = false;

function ensureBoxHooks(): void {
  if (boxHooksConnected) return;
  boxHooksConnected = true;
  setI18nBoxHooks(runWithInitBox, evictTplBox);
}

/** Obtain the stable lightweight handle for a compiler-assigned i18n scope ID. */
export function _is(id: string): I18nScope {
  ensureBoxHooks();
  return getI18nScope(id);
}

/** Read a static localized string program from an admitted i18n scope. */
export const _ix = getStaticMessage;

/** Format a dynamic localized message program with zero per-call argument arrays. */
export const _im = formatDynamicMessage;

/** Coalesced i18n scope loader used by generated lazy and route loaders. */
export const _ip = prepareI18n;

/** Iteratively collect `DocumentFragment` (`0`) and descendant `Element`s in pre-order. */
function collectPreOrder(root: DocumentFragment): Node[] {
  const out: Node[] = [root];
  const stack: Node[] = [];
  for (let child = root.lastChild; child; child = child.previousSibling) {
    if (child.nodeType === 1) stack.push(child);
  }
  while (stack.length > 0) {
    const el = stack.pop()!;
    out.push(el);
    for (let child = el.lastChild; child; child = child.previousSibling) {
      if (child.nodeType === 1) stack.push(child);
    }
  }
  return out;
}

/**
 * Populate static localized text nodes and inert attributes on a cold-parsed
 * template `DocumentFragment` before cloning and custom-element upgrade.
 *
 * `parentIndex === 0` addresses `frag` itself; `1..N` address descendant
 * elements in depth-first pre-order. Never uses dynamic HTML sinks.
 */
export function _ii(
  frag: DocumentFragment,
  targets: readonly (readonly [number, string | number, string])[],
): void {
  const len = targets.length;
  if (len === 0) return;
  let needsWalk = false;
  for (let i = 0; i < len; i++) {
    if (targets[i][0] > 0) {
      needsWalk = true;
      break;
    }
  }
  const els = needsWalk ? collectPreOrder(frag) : undefined;
  for (let i = 0; i < len; i++) {
    const entry = targets[i];
    const parentIdx = entry[0];
    const slot = entry[1];
    const value = entry[2];
    if (typeof parentIdx !== 'number' || !Number.isInteger(parentIdx) || parentIdx < 0) {
      fail(`Invalid i18n target element index ${String(parentIdx)}.`);
    }
    const parent = parentIdx === 0 ? frag : els?.[parentIdx];
    if (!parent) {
      fail(`Out-of-range i18n target element index ${parentIdx}.`);
    }
    if (typeof slot === 'number') {
      if (!Number.isInteger(slot) || slot < 0 || slot >= parent.childNodes.length) {
        fail(`Out-of-range i18n text node index ${String(slot)} on target element ${parentIdx}.`);
      }
      const child = parent.childNodes[slot];
      if (child.nodeType === 3) {
        (child as CharacterData).data = value;
      } else if (child.nodeType === 8 && child.nodeValue === '') {
        // The inert HTML parser would merge text across a removed directive.
        // Replace its one-node separator before cloning, never on adoption.
        child.replaceWith(frag.ownerDocument.createTextNode(value));
      } else {
        fail(`Expected text node at index ${slot} on target element ${parentIdx}.`);
      }
    } else if (typeof slot === 'string' && slot.length > 0 && parent.nodeType === 1) {
      (parent as Element).setAttribute(slot, value);
    } else {
      fail(`Invalid i18n attribute target "${String(slot)}" on target element ${parentIdx}.`);
    }
  }
}

/**
 * Return a cached, evictable localized fast-leaf `<for>` row prototype `Element`.
 *
 * Stored on the owning `I18nScope` handle so `collectI18n()` releases both the
 * leaf prototype and any underlying parsed `<template>` fragment.
 */
export function _il(
  scope: I18nScope,
  box: AotHtmlBox,
  ops?: readonly number[],
  txSlots?: readonly number[],
): Element {
  ensureBoxHooks();
  let cache = scope.l;
  let proto = cache?.get(box);
  if (!proto) {
    if (!scope.m) missingPackError(scope.id);
    proto = _el(box, ops, txSlots);
    if (!cache) scope.l = cache = new Map();
    cache.set(box, proto);
  }
  return proto;
}
