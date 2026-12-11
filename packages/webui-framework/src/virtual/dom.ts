// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared DOM, spacer, ShadowRoot-safe focus/popover, and ARIA helpers for
 * `@microsoft/webui-framework/virtual/*`.
 */

import { dotWalk, lastInstanceNode } from '../element/diff.js';
import type { RepeatKey, TemplateInstance } from '../element/types.js';
import { getTemplateFragment } from '../template-content.js';
import type { PathSpec, TemplateBlockMeta, TemplateMeta, VirtualPlanV1, VirtualSeedV1 } from '../template-types.js';
import {
  CONTAINER_LIST,
  CONTAINER_TABLE_BODY,
  VIRTUAL_BASE_CSS,
  type VirtualHostElement,
} from './types.js';

const styledRoots = new WeakSet<Node>();
const sharedSheets = new WeakMap<Document, CSSStyleSheet>();
const politeRegions = new WeakMap<Document, HTMLElement>();
const savedSeeds = new WeakMap<Element, VirtualSeedV1>();
const SEMANTIC_POS_ROLES = new Set(['option', 'listitem', 'article']);

function rootNodeFor(node: Node): Node {
  let cur: Node = node;
  while (cur.parentNode) cur = cur.parentNode;
  return cur;
}

/** Ensure static virtualizer base CSS exists in the element's Document or ShadowRoot. */
export function ensureVirtualBaseCss(node: Node): void {
  const doc = node.ownerDocument;
  if (!doc) return;
  const root = rootNodeFor(node);
  const isDoc = root.nodeType === 9;
  // Detached client staging roots (DocumentFragment / staging element) are not
  // cached so CSS installs once the list attaches to its real Document/ShadowRoot.
  if (!isDoc && !(root.nodeType === 11 && (root as ShadowRoot).host)) return;
  if (styledRoots.has(root)) return;
  styledRoots.add(root);

  const sel = 'style[data-webui-resource="webui-virtual-ssr"]';
  if ((root as ParentNode).querySelector(isDoc ? `style[data-webui-render-policy],${sel}` : sel)) return;
  if (!isDoc && 'adoptedStyleSheets' in root && typeof CSSStyleSheet === 'function') {
    try {
      let sheet = sharedSheets.get(doc);
      if (!sheet) {
        sheet = new CSSStyleSheet();
        sheet.replaceSync(VIRTUAL_BASE_CSS);
        sharedSheets.set(doc, sheet);
      }
      const sr = root as ShadowRoot;
      if (!sr.adoptedStyleSheets.includes(sheet)) sr.adoptedStyleSheets = [...sr.adoptedStyleSheets, sheet];
      return;
    } catch {
      // Fall back to <style> element.
    }
  }
  const target = isDoc ? (doc.head ?? doc.documentElement) : (root as ParentNode);
  if (!target) return;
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

export function parentAcrossShadow(node: Node): Node | null {
  return node.parentNode ?? (node.nodeType === 11 ? (node as ShadowRoot).host : null);
}

/** Cross-realm ShadowRoot-safe ancestry check (`nodeType === 11` + `.host`). */
export function containsAcrossShadow(ancestor: Node, descendant: Node | null): boolean {
  let cur: Node | null = descendant;
  while (cur) {
    if (cur === ancestor) return true;
    cur = parentAcrossShadow(cur);
  }
  return false;
}

/** Cross-ShadowRoot ancestor lookup by static element `id`. */
export function findEnclosingById(el: HTMLElement, id: string): HTMLElement | null {
  let cur = parentAcrossShadow(el);
  while (cur) {
    if (cur.nodeType === 1 && (cur as HTMLElement).id === id) return cur as HTMLElement;
    cur = parentAcrossShadow(cur);
  }
  return null;
}

/** Create a host-valid inert `aria-hidden` spacer element. */
export function createSpacerElement(
  doc: Document,
  plan: VirtualPlanV1,
  token: 'start' | 'end' | 'gap' | 'grid-start' | 'grid-end' | 'grid-gap',
): HTMLElement {
  const el = doc.createElement(plan.ck === CONTAINER_LIST ? 'li' : plan.ck === CONTAINER_TABLE_BODY ? 'tr' : 'div');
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
  const target = (plan.ck === CONTAINER_TABLE_BODY
    ? spacer.firstElementChild
    : spacer) as HTMLElement | null;
  if (!target) return;
  const value = `${px > 0 ? Math.round(px * 100) / 100 : 0}px`;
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
  if (!nodes.length) return cursor;
  const first = nodes[0];
  const last = lastInstanceNode(instance)!;
  const ref = cursor ? cursor.nextSibling : container.firstChild;
  if (first !== ref || first.parentNode !== container) {
    for (let node: Node | null = first; node;) {
      const next: Node | null = node === last ? null : node.nextSibling;
      moveNodeBefore(container, node, ref);
      node = next;
    }
  }
  return last;
}

export function firstRowElement(instance: TemplateInstance): Element | null {
  let node: Node | null = instance.nodes[0] ?? null;
  const end = lastInstanceNode(instance);
  while (node && node.nodeType !== 1) node = node === end ? null : node.nextSibling;
  return node as Element | null;
}

export function extractItemKey(
  item: unknown,
  keyPath: PathSpec | undefined,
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

const ARIA_ATTRS = ['aria-setsize', 'aria-posinset', 'aria-colindex', 'aria-rowindex'] as const;

/**
 * Detect whether a row/cell block's root element (pre-order index `1`)
 * explicitly authors static or dynamic positional ARIA attributes
 * (`1=aria-setsize`, `2=aria-posinset`, `4=aria-colindex`, `8=aria-rowindex`).
 * When `allowBranch` is true, returns `-1` for top-level `<if>` branching
 * blocks so each rendered instance resolves its active branch's root attributes.
 */
export function detectAuthoredAriaPosMask(
  meta: TemplateBlockMeta | undefined,
  allowBranch?: boolean,
): number {
  if (!meta) return 0;
  const h = meta.h;
  const hasDoc = typeof document !== 'undefined';
  if (allowBranch && meta.c?.length && (!h || (hasDoc && !getTemplateFragment(meta).firstElementChild))) {
    return -1;
  }
  let m = 0;
  if (hasDoc && h) {
    const l = h.toLowerCase();
    for (let i = 0; i < 4; i++) {
      if (l.includes(ARIA_ATTRS[i])) {
        const root = getTemplateFragment(meta).firstElementChild;
        if (root) for (let j = i; j < 4; j++) if (root.hasAttribute(ARIA_ATTRS[j])) m |= 1 << j;
        break;
      }
    }
  }
  const { a, ag } = meta;
  if (a && ag) {
    for (const [t, s, c] of ag) {
      if (t !== 1) continue;
      for (let j = 0; j < c; j++) {
        const e = a[s + j];
        if (!e) continue;
        const l = e[0].toLowerCase();
        const k = (e[1] === 1 || e[1] > 3) && l.startsWith('aria') && l[4] !== '-' ? `aria-${l.slice(4)}` : l;
        const idx = ARIA_ATTRS.indexOf(k as (typeof ARIA_ATTRS)[number]);
        if (idx >= 0) m |= 1 << idx;
      }
    }
  }
  return m;
}

/** Resolve the authored positional ARIA mask for a materialized row/cell instance. */
export function resolveInstanceAriaPosMask(
  host: VirtualHostElement,
  instance: TemplateInstance,
  blockMask: number,
  fallbackFragment?: TemplateMeta,
): number {
  if (blockMask >= 0) return blockMask;
  for (const b of instance.conds) {
    if (b.instance) {
      return detectAuthoredAriaPosMask(
        host.$block(b.blockIndex, b.instance.fragment ?? instance.fragment ?? fallbackFragment),
      );
    }
  }
  return 0;
}

export function setAttrIfDiff(el: Element, k: string, v: string): void {
  if (el.getAttribute(k) !== v) el.setAttribute(k, v);
}

export function setRowAriaPosition(
  el: Element | null,
  globalIndex: number,
  total: number,
  isListContainer: boolean,
  authoredMask = 0,
  tableHeaderRows = -1,
): void {
  if (!el || total <= 0) return;
  const role = el.getAttribute('role');
  // `role="treeitem"` uses sibling-scoped counts, never flat global list indices.
  if (role === 'treeitem') return;
  if (tableHeaderRows >= 0 || el.localName === 'tr' || role === 'row') {
    if ((authoredMask & 8) === 0) {
      setAttrIfDiff(el, ARIA_ATTRS[3], String(Math.max(0, tableHeaderRows) + globalIndex + 1));
    }
    return;
  }
  if ((authoredMask & 3) === 3) return;
  if (!isListContainer && (!role || !SEMANTIC_POS_ROLES.has(role))) return;
  if ((authoredMask & 1) === 0) setAttrIfDiff(el, ARIA_ATTRS[0], String(total));
  if ((authoredMask & 2) === 0) setAttrIfDiff(el, ARIA_ATTRS[1], String(globalIndex + 1));
}

export function resolveNonNegativeInt(value: unknown, fallback: number): number {
  const n = typeof value === 'number' || (typeof value === 'string' && value.trim()) ? Number(value) : -1;
  return Number.isFinite(n) && n >= 0 ? Math.floor(n) : fallback;
}

function parseSeed(el: Element): VirtualSeedV1 | undefined {
  const raw = el.getAttribute('data-wv-seed');
  return raw ? consumeSeedById(Number(raw)) : undefined;
}

export function snapshotSeeds(root: ParentNode | null | undefined, doc?: Document | null): void {
  const seeds = typeof window !== 'undefined'
    ? (window.__webui as { virtualSeeds?: VirtualSeedV1[] } | undefined)?.virtualSeeds
    : undefined;
  if (!seeds?.length) return;
  const stack: ParentNode[] = [];
  if (doc && doc !== root) stack.push(doc);
  if (root) stack.push(root);
  while (stack.length && seeds.length) {
    for (const el of stack.pop()!.querySelectorAll('*')) {
      const seed = savedSeeds.has(el) ? undefined : parseSeed(el);
      if (seed) savedSeeds.set(el, seed);
      if (el.shadowRoot) stack.push(el.shadowRoot);
    }
  }
}

export function consumeRepeatSeed(anchor: Comment | null, endMarker: Comment | null): VirtualSeedV1 | undefined {
  for (let c = anchor?.nextSibling ?? null; c && c !== endMarker; c = c.nextSibling) {
    if (c.nodeType !== 1) continue;
    const el = c as Element;
    const seed = savedSeeds.get(el) ?? parseSeed(el);
    if (seed) { savedSeeds.delete(el); return seed; }
  }
  return undefined;
}

export function consumeSeedById(seedId: number | null): VirtualSeedV1 | undefined {
  if (seedId === null || typeof window === 'undefined') return undefined;
  const w = window.__webui as (Record<string, unknown> & { virtualSeeds?: VirtualSeedV1[] }) | undefined;
  const seeds = w?.virtualSeeds;
  const idx = Array.isArray(seeds) ? seeds.findIndex((s) => s?.id === seedId) : -1;
  if (idx < 0) return undefined;
  const seed = seeds!.splice(idx, 1)[0];
  if (!seeds!.length) delete w!.virtualSeeds;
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
  const ok = (x: HTMLElement): boolean => x.hasAttribute('tabindex') || x.tabIndex >= 0;
  let t = el as HTMLElement | null;
  if (t && !ok(t)) {
    t = t.querySelector<HTMLElement>(
      'a[href],:is(button,input,select,textarea):not([disabled]),[tabindex]:not([tabindex="-1"])',
    ) ?? t;
  }
  t ??= fallbackContainer;
  if (!ok(t)) t.setAttribute('tabindex', '-1');
  t.focus({ preventScroll: true });
}

function isPopOpen(el: Element): boolean {
  try { return el.matches(':popover-open'); } catch { return false; }
}

/** Iteratively inspect `el` and any open descendant ShadowRoots for active popovers or dialogs. */
export function hasOpenPopoverOrDialog(el: Element): boolean {
  const stack: Element[] = [el];
  while (stack.length > 0) {
    const cur = stack.pop()!;
    if (isPopOpen(cur) || (cur.localName === 'dialog' && (cur as HTMLDialogElement).open)) return true;
    const targetId = cur.getAttribute('popovertarget');
    if (targetId) {
      const root = rootNodeFor(cur) as Document | ShadowRoot;
      const pop = typeof root.getElementById === 'function' ? root.getElementById(targetId) : null;
      if (pop && isPopOpen(pop)) return true;
    }
    for (let c = cur.shadowRoot?.firstElementChild; c; c = c.nextElementSibling) stack.push(c);
    for (let c = cur.firstElementChild; c; c = c.nextElementSibling) stack.push(c);
  }
  return false;
}
