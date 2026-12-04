// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared DOM, spacer, ShadowRoot-safe focus/popover, and ARIA helpers for
 * `@microsoft/webui-framework/virtual/*`.
 */

import { dotWalk } from '../element/diff.js';
import type { RepeatKey, TemplateInstance } from '../element/types.js';
import type { TemplateBlockMeta, VirtualPlanV1, VirtualSeedV1 } from '../template-types.js';
import {
  CONTAINER_LIST,
  CONTAINER_TABLE_BODY,
  VIRTUAL_BASE_CSS,
} from './types.js';

const styledRoots = new WeakSet<Node>();
const sharedSheets = new WeakMap<Document, CSSStyleSheet>();
const politeRegions = new WeakMap<Document, HTMLElement>();
const SEMANTIC_POS_ROLES = new Set(['option', 'listitem', 'article', 'row']);

export function rootNodeFor(node: Node): Node {
  let cur: Node = node;
  while (cur.parentNode) cur = cur.parentNode;
  return cur;
}

/** Ensure static virtualizer base CSS exists in the element's Document or ShadowRoot. */
export function ensureVirtualBaseCss(node: Node): void {
  const doc = node.ownerDocument;
  if (!doc) return;
  const root = rootNodeFor(node);
  if (styledRoots.has(root)) return;
  styledRoots.add(root);

  if (root.nodeType === 9) {
    if (doc.querySelector('style[data-webui-render-policy],style[data-webui-resource="webui-virtual-ssr"]')) {
      return;
    }
    const target = doc.head ?? doc.documentElement;
    if (target) appendBaseStyle(doc, target);
    return;
  }
  if (root.nodeType === 11) {
    const sr = root as ShadowRoot;
    if (sr.querySelector('style[data-webui-resource="webui-virtual-ssr"]')) return;
    if ('adoptedStyleSheets' in sr && typeof CSSStyleSheet === 'function') {
      try {
        let sheet = sharedSheets.get(doc);
        if (!sheet) {
          sheet = new CSSStyleSheet();
          sheet.replaceSync(VIRTUAL_BASE_CSS);
          sharedSheets.set(doc, sheet);
        }
        if (!sr.adoptedStyleSheets.includes(sheet)) {
          sr.adoptedStyleSheets = [...sr.adoptedStyleSheets, sheet];
        }
        return;
      } catch {
        // Fall back to <style> element.
      }
    }
    appendBaseStyle(doc, sr);
  }
}

function appendBaseStyle(doc: Document, target: ParentNode): void {
  const style = doc.createElement('style');
  style.setAttribute('data-webui-resource', 'webui-virtual-ssr');
  style.setAttribute('data-webui-strategy', 'style');
  const nonce = (doc.defaultView as (Window & { __webui?: { nonce?: string } }) | null)?.__webui?.nonce;
  if (nonce) style.setAttribute('nonce', nonce);
  style.textContent = VIRTUAL_BASE_CSS;
  target.appendChild(style);
}

/** Cross-realm ShadowRoot-safe deep activeElement lookup. */
export function deepActiveElement(doc: Document): Element | null {
  let active: Element | null = doc.activeElement;
  while (active && active.shadowRoot?.activeElement) {
    active = active.shadowRoot.activeElement;
  }
  return active;
}

/** Cross-realm ShadowRoot-safe ancestry check (`nodeType === 11` + `.host`). */
export function containsAcrossShadow(ancestor: Node, descendant: Node | null): boolean {
  let cur: Node | null = descendant;
  while (cur) {
    if (cur === ancestor) return true;
    cur = cur.parentNode ?? (cur.nodeType === 11 ? (cur as ShadowRoot).host : null);
  }
  return false;
}

/** Create a host-valid inert `aria-hidden` spacer element. */
export function createSpacerElement(
  doc: Document,
  plan: VirtualPlanV1,
  token: 'start' | 'end' | 'gap' | 'grid-start' | 'grid-end',
): HTMLElement {
  const tag = plan.ck === CONTAINER_LIST ? 'li' : plan.ck === CONTAINER_TABLE_BODY ? 'tr' : 'div';
  const el = doc.createElement(tag);
  el.setAttribute('aria-hidden', 'true');
  el.setAttribute('role', 'presentation');
  el.setAttribute('data-wv-spacer', token);
  if (plan.ck === CONTAINER_TABLE_BODY) {
    const td = doc.createElement('td');
    td.setAttribute('colspan', String(Math.max(1, plan.tc ?? 1)));
    el.appendChild(td);
  }
  return el;
}

/** Write spacer block-size via CSSOM (strict CSP safe, skips no-op writes). */
export function setSpacerHeight(spacer: Element, plan: VirtualPlanV1, px: number): void {
  const clamped = px > 0 ? Math.round(px * 100) / 100 : 0;
  const target = (plan.ck === CONTAINER_TABLE_BODY
    ? spacer.firstElementChild
    : spacer) as HTMLElement | null;
  if (!target) return;
  const value = clamped > 0 ? `${clamped}px` : '0px';
  if (target.style.blockSize !== value) target.style.blockSize = value;
  if (spacer.hasAttribute('data-wv-s')) spacer.removeAttribute('data-wv-s');
}

/** Progressive `Element.prototype.moveBefore()` with safe `insertBefore` fallback. */
export function moveNodeBefore(container: ParentNode & Node, node: Node, ref: Node | null): void {
  if (node.parentNode === container && node.nextSibling === ref) return;
  const parent = container as ParentNode & { moveBefore?: (n: Node, r: Node | null) => void };
  if (typeof parent.moveBefore === 'function' && node.isConnected && container.isConnected) {
    try {
      parent.moveBefore(node, ref);
      return;
    } catch {
      // Fall through to insertBefore.
    }
  }
  container.insertBefore(node, ref);
}

/** Move all top-level nodes of a `TemplateInstance` immediately after `cursor`. */
export function moveInstanceAfter(
  cursor: Node | null,
  container: ParentNode & Node,
  instance: TemplateInstance,
): Node | null {
  const nodes = instance.nodes;
  if (nodes.length === 0) return cursor;
  const ref = cursor ? cursor.nextSibling : container.firstChild;
  if (nodes[0] === ref && nodes[0].parentNode === container) {
    return nodes[nodes.length - 1];
  }
  for (let i = 0; i < nodes.length; i++) moveNodeBefore(container, nodes[i], ref);
  return nodes[nodes.length - 1];
}

export function firstRowElement(instance: TemplateInstance): Element | null {
  for (let i = 0; i < instance.nodes.length; i++) {
    if (instance.nodes[i].nodeType === 1) return instance.nodes[i] as Element;
  }
  return null;
}

export function extractItemKey(
  item: unknown,
  keyPath: string | undefined,
  fallbackIndex: number,
): RepeatKey {
  if (keyPath !== undefined) {
    const value = keyPath ? dotWalk(item, keyPath, 0) : item;
    if (typeof value === 'string' || (typeof value === 'number' && Number.isFinite(value))) {
      return value;
    }
  }
  return fallbackIndex;
}

/** Detect whether a row template explicitly authors `aria-setsize` / `aria-posinset`. */
export function detectAuthoredAriaPosMask(meta: TemplateBlockMeta | undefined): number {
  if (!meta) return 0;
  let mask = 0;
  if (meta.h.includes('aria-setsize')) mask |= 1;
  if (meta.h.includes('aria-posinset')) mask |= 2;
  const attrs = meta.a;
  if (attrs) {
    for (let i = 0; i < attrs.length; i++) {
      const name = attrs[i][0];
      if (name === 'aria-setsize') mask |= 1;
      else if (name === 'aria-posinset') mask |= 2;
    }
  }
  return mask;
}

export function setRowAriaPosition(
  el: Element | null,
  globalIndex: number,
  total: number,
  isListContainer: boolean,
  authoredMask = 0,
): void {
  if (!el || total <= 0 || authoredMask === 3) return;
  const role = el.getAttribute('role');
  // `role="treeitem"` uses sibling-scoped counts, never flat global list indices.
  if (role === 'treeitem') return;
  if (!isListContainer && (!role || !SEMANTIC_POS_ROLES.has(role))) return;
  if ((authoredMask & 1) === 0) {
    const setSize = String(total);
    if (el.getAttribute('aria-setsize') !== setSize) el.setAttribute('aria-setsize', setSize);
  }
  if ((authoredMask & 2) === 0) {
    const posInSet = String(globalIndex + 1);
    if (el.getAttribute('aria-posinset') !== posInSet) el.setAttribute('aria-posinset', posInSet);
  }
}

export function resolveNonNegativeInt(value: unknown, fallback: number): number {
  if (typeof value === 'number' && Number.isFinite(value) && value >= 0) return Math.floor(value);
  if (typeof value === 'string') {
    const parsed = Number(value.trim());
    if (Number.isFinite(parsed) && parsed >= 0) return Math.floor(parsed);
  }
  return fallback;
}

export function consumeNextSeed(): VirtualSeedV1 | undefined {
  if (typeof window === 'undefined') return undefined;
  const w = window.__webui as (Record<string, unknown> & { virtualSeeds?: VirtualSeedV1[] }) | undefined;
  const seeds = w?.virtualSeeds;
  if (!Array.isArray(seeds) || seeds.length === 0) return undefined;
  const seed = seeds.shift();
  if (seeds.length === 0 && w) delete w.virtualSeeds;
  return seed;
}

export function announcePolite(doc: Document, message: string): void {
  if (!doc.body) return;
  let region = politeRegions.get(doc);
  if (!region || !region.isConnected) {
    region = doc.createElement('div');
    region.setAttribute('role', 'status');
    region.setAttribute('aria-live', 'polite');
    region.setAttribute('aria-atomic', 'true');
    region.style.cssText = 'position:fixed;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)';
    doc.body.appendChild(region);
    politeRegions.set(doc, region);
  }
  region.textContent = '';
  region.textContent = message;
}

export function focusRowElement(el: Element | null, fallbackContainer: HTMLElement): void {
  const target = el as HTMLElement | null;
  if (target) {
    if (target.hasAttribute('tabindex') || (typeof target.tabIndex === 'number' && target.tabIndex >= 0)) {
      target.focus({ preventScroll: true });
      return;
    }
    const focusable = target.querySelector<HTMLElement>(
      'a[href],button:not([disabled]),input:not([disabled]),select:not([disabled]),textarea:not([disabled]),[tabindex]:not([tabindex="-1"])',
    );
    if (focusable) {
      focusable.focus({ preventScroll: true });
      return;
    }
    if (!target.hasAttribute('tabindex')) target.setAttribute('tabindex', '-1');
    target.focus({ preventScroll: true });
    return;
  }
  if (!fallbackContainer.hasAttribute('tabindex')) fallbackContainer.setAttribute('tabindex', '-1');
  fallbackContainer.focus({ preventScroll: true });
}

export function hasOpenPopoverOrDialog(el: Element): boolean {
  try {
    if (el.matches(':popover-open') || el.querySelector(':popover-open')) return true;
  } catch {
    // Ignore engines lacking :popover-open.
  }
  if ((el.localName === 'dialog' && (el as HTMLDialogElement).open) || el.querySelector('dialog[open]')) {
    return true;
  }
  const invokers = el.querySelectorAll('[popovertarget]');
  for (let i = 0; i < invokers.length; i++) {
    const id = invokers[i].getAttribute('popovertarget');
    if (!id) continue;
    const root = rootNodeFor(el) as Document | ShadowRoot;
    const pop = typeof root.getElementById === 'function' ? root.getElementById(id) : null;
    if (pop) {
      try {
        if (pop.matches(':popover-open')) return true;
      } catch {
        // Ignore.
      }
    }
  }
  return false;
}
