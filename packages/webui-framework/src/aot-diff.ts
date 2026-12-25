// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Unified structural `<if>` and `<for>` reconciliation for Build-time AOT Client JS.
 *
 * Keeps a dedicated OSR-friendly single-pass fast path (`syncLeafFastKeyed`) for
 * monomorphic single-object leaf rows (`f === 0`), while sharing the general
 * prefix/suffix, batch-insert/replace, bulk-clear, and LIS + `moveBefore()` core
 * between leaf and general structural blocks to minimize shipped JS and V8 heap.
 */

import { MARKER_COND_START, type SSRRepeatRange } from './element/markers.js';
import { pathString } from './element/path.js';
import { renderWork } from './render-completion-contract.js';
import {
  _mv,
  EMPTY,
  hydrateFallbackAnchor,
  removeNodes,
  setDeferStaleHook,
  setHydrateViewHook,
  withRenderRemoval,
} from './aot-dom.js';
import type {
  AotBlockSpec,
  AotGeneralRepeat,
  AotHost,
  AotKey,
  AotKeyFn,
  AotLeafRepeat,
  AotLeafRow,
  AotLeafSpec,
  AotRepeat,
  AotRootBlockSpec,
  AotScope,
  AotView,
} from './aot-types.js';
import type { PathSpec } from './template-types.js';

declare const __WEBUI_DEV__: boolean;

const EMPTY_ITEMS: readonly unknown[] = [];

// ── Node-Range & Disposal Utilities ─────────────────────────────────

function lastNonEmptyView(
  views: readonly AotView[],
  count: number,
  parent?: Node | null,
): AotView | undefined {
  while (count--) {
    const v = views[count];
    if (v?.n.length && (parent === undefined || v.n[0].parentNode === parent)) return v;
  }
}

function findRootRepeat(root: AotView, start: Node): AotRepeat | undefined {
  const container = root.c;
  let cur: AotView | undefined = root;
  let stack: AotView[] | undefined;
  while (cur) {
    for (let i = 0; i < cur.rp.length; i++) if (cur.rp[i].a === start) return cur.rp[i];
    for (let i = 0; i < cur.cd.length; i++) {
      const slot = cur.cd[i];
      if (slot && (slot as AotView).up && (slot as AotView).c === container) {
        (stack ??= []).push(slot as AotView);
      }
    }
    cur = stack?.pop();
  }
}

export function lastViewNode(view: AotView): Node | null {
  let cur: AotView | undefined = view;
  let last: Node | null = null;
  while (cur) {
    const nodes = cur.n;
    if (!nodes.length) return last;
    last = nodes[nodes.length - 1];
    if (last.nodeType !== 8) return last;
    const rep = findRootRepeat(cur, last);
    if (!rep) return last;
    if (rep.f === 0) {
      const tail = rep.rs.length ? rep.rs[rep.rs.length - 1].n : null;
      return tail && tail.parentNode === last.parentNode ? tail : last;
    }
    cur = lastNonEmptyView(rep.rs, rep.rs.length, last.parentNode);
  }
  return last;
}

function lastRepeatNode(rep: AotRepeat, count = rep.rs.length): Node | null {
  if (rep.f === 0) {
    const p = rep.a?.parentNode;
    while (count--) if (rep.rs[count].n.parentNode === p) return rep.rs[count].n;
    return rep.a;
  }
  const v = lastNonEmptyView(rep.rs, count, rep.a?.parentNode);
  return v ? lastViewNode(v) : rep.a;
}

/** Snapshot live siblings strictly between `start` and `end`, skipping descendant repeat items and stale markers with exact-sized arrays. */
export function _rn(
  start: Node,
  end: Node | null,
  owner?: AotView,
  stale?: ReadonlySet<Node>,
): Node[] {
  if (drainingHydrate && !stale) return EMPTY;
  const first = start.nextSibling;
  if (!first || first === end) return [];
  const skip = !!owner && (owner.rp.length > 0 || owner.cd.length > 0);
  const parent = start.parentNode;
  let count = 0;
  let n0: Node | undefined;
  let n1: Node | undefined;
  for (let node: Node | null = first; node && node !== end; node = node.nextSibling) {
    if (stale?.has(node)) continue;
    if (count === 0) n0 = node;
    else if (count === 1) n1 = node;
    count++;
    if (skip && node.nodeType === 8) {
      const rep = findRootRepeat(owner!, node);
      const tail = rep && lastRepeatNode(rep);
      if (tail && tail.parentNode === parent) node = tail;
    }
  }
  if (!count) return [];
  if (count === 1) return [n0!];
  if (count === 2) return [n0!, n1!];
  const out = new Array<Node>(count);
  let i = 0;
  for (let node: Node | null = first; node && node !== end; node = node.nextSibling) {
    if (stale?.has(node)) continue;
    out[i++] = node;
    if (skip && node.nodeType === 8) {
      const rep = findRootRepeat(owner!, node);
      const tail = rep && lastRepeatNode(rep);
      if (tail && tail.parentNode === parent) node = tail;
    }
  }
  return out;
}

/** Relocate container references across a newly mounted subtree from staging root to live parent. */
export function _rc(
  root: AotView,
  prev: (ParentNode & Node) | null,
  next: (ParentNode & Node) | null,
): void {
  if (prev === next) return;
  const stack: AotView[] = [root];
  while (stack.length) {
    const cur = stack.pop()!;
    if (cur.c === prev) cur.c = next;
    for (let i = 0; i < cur.rp.length; i++) {
      const rep = cur.rp[i];
      if (rep.c === prev) rep.c = next;
      if (rep.f === 1) for (let j = 0; j < rep.rs.length; j++) stack.push(rep.rs[j]);
    }
    for (let i = 0; i < cur.cd.length; i++) {
      const slot = cur.cd[i];
      if (slot && (slot as AotView).up) stack.push(slot as AotView);
    }
  }
}

function moveViewBefore(ref: Node | null, container: ParentNode & Node, view: AotView): Node | null {
  const nodes = view.n;
  if (!nodes.length) return null;
  const first = nodes[0];
  const p = first.parentNode;
  if (!p && nodes.length === 1) return (container.insertBefore(first, ref), first);
  if (p && p !== container && p.nodeType === 11 && !(p as ShadowRoot).host) {
    const last = p.lastChild;
    container.insertBefore(p, ref);
    return last;
  }
  const last = lastViewNode(view)!;
  if (first === ref || (p === container && last.nextSibling === ref)) return last;
  for (let node: Node | null = first; node;) {
    const next: Node | null = node === last ? null : node.nextSibling;
    _mv(container, node, ref);
    node = next;
  }
  return last;
}

function insertViewBefore(host: AotHost, ref: Node | null, container: ParentNode & Node, view: AotView): void {
  _rc(view, view.c, container);
  host.$b(() => { moveViewBefore(ref, container, view); });
}

function swapOwnedRange(
  owner: AotView,
  current: Node | readonly Node[],
  replacement: Node | readonly Node[],
  rangeLast?: Node | null,
): void {
  const curIsArr = Array.isArray(current);
  const first = curIsArr ? current[0] : (current as Node);
  if (!first) return;
  const count = curIsArr ? current.length : 1;
  const last = curIsArr ? current[count - 1] : first;
  const container = first.parentNode;
  const repIsArr = Array.isArray(replacement);
  for (let v: AotView | undefined = owner; container && v && v.c === container; v = v.p) {
    const nodes = v.n;
    const index = nodes.indexOf(first);
    if (index < 0) continue;
    const end = rangeLast && rangeLast !== last ? nodes.indexOf(rangeLast, index) : -1;
    const span = end >= index ? end - index + 1 : nodes[index + count - 1] === last ? count : 0;
    if (span > 0) {
      if (repIsArr) nodes.splice(index, span, ...replacement);
      else nodes.splice(index, span, replacement as Node);
    }
  }
}

function commitKeys(rep: AotRepeat): void {
  const tmp = rep.ks;
  rep.ks = rep.nk;
  (rep.nk = tmp).length = 0;
}

function clearKeys(rep: AotRepeat): void {
  rep.ks.length = rep.nk.length = 0;
  rep.mp?.clear();
}

function clearRepeatBulk(
  host: AotHost,
  rep: AotRepeat,
  container: ParentNode & Node,
  keepLead?: boolean,
): boolean {
  const a = rep.a;
  const lead = container.firstChild;
  const hasLead = !!(keepLead && lead && lead !== a && lead.nodeType === 8 && lead.nextSibling === a);
  const len = rep.rs.length;
  if (!len || container.nodeType !== 1 || !a || (a !== lead && !hasLead)) return false;
  const first = rep.f === 0 ? rep.rs[0].n : rep.rs[0].n[0];
  const last = rep.f === 0 ? rep.rs[len - 1].n : lastViewNode(rep.rs[len - 1]);
  if (a.nextSibling !== first || last !== container.lastChild) return false;
  const wipe = (): void => {
    container.textContent = '';
    if (hasLead) container.appendChild(lead!);
    container.appendChild(a);
  };
  if (rep.f === 0) {
    if (typeof window < 'u') window.__webuiCaptureStyles?.([container]);
    if (renderWork) withRenderRemoval(a, null, wipe);
    else wipe();
  } else {
    for (let i = 0; i < len; i++) disposeView(host, rep.rs[i], 2);
    if (typeof window < 'u') window.__webuiCaptureStyles?.([container]);
    withRenderRemoval(a, null, wipe);
  }
  return true;
}

function removeLeafNode(el: Element): void {
  const parent = el.parentNode;
  if (!parent) return;
  if (typeof window < 'u') window.__webuiCaptureStyles?.([el]);
  if (renderWork) withRenderRemoval(el, el, () => { parent.removeChild(el); });
  else parent.removeChild(el);
}

function removeEntry(host: AotHost, rep: AotRepeat, entry: AotLeafRow | AotView): void {
  if (rep.f === 0) removeLeafNode((entry as AotLeafRow).n);
  else disposeView(host, entry as AotView, true);
}

/** Iteratively dispose a view and all nested conditionals/repeats with zero retained references. */
export function disposeView(host: AotHost, root: AotView, remove: boolean | 2): void {
  let stack: AotView[] | undefined;
  for (let view: AotView | undefined = root; view; view = stack?.pop()) {
    const refs = view.rf;
    if (refs) {
      if (remove) {
        const rec = host as unknown as Record<string, unknown>;
        for (let i = 0; i < refs.length; i += 2) {
          const name = refs[i] as string;
          if (rec[name] === refs[i + 1]) rec[name] = undefined;
        }
      }
      refs.length = 0;
      view.rf = undefined;
    }
    const listeners = view.ls;
    if (listeners) {
      if (Array.isArray(listeners)) {
        for (let i = 0; i < listeners.length; i++) {
          const l = listeners[i];
          if (l) l.t.removeEventListener(l.e, l, l.c);
        }
        listeners.length = 0;
      } else {
        listeners.t.removeEventListener(listeners.e, listeners, listeners.c);
      }
      view.ls = undefined;
    }
    for (let i = 0; i < view.rp.length; i++) {
      const rep = view.rp[i];
      if (!rep) continue;
      if (rep.f === 0) {
        if (remove === true && rep.rs.length && (!rep.c || rep.rs.length < 2 || !clearRepeatBulk(host, rep, rep.c, true))) {
          for (let j = 0; j < rep.rs.length; j++) if (rep.rs[j]) removeLeafNode(rep.rs[j].n);
        }
      } else if (remove !== true || rep.rs.length < 2 || !rep.c || rep.c !== view.c || !clearRepeatBulk(host, rep, rep.c, true)) {
        for (let j = 0; j < rep.rs.length; j++) if (rep.rs[j]) (stack ??= []).push(rep.rs[j]);
      }
      rep.rs.length = 0;
      clearKeys(rep);
      rep.c = rep.a = null;
      rep.s = undefined;
    }
    if (remove === true) removeNodes(view.n);
    for (let i = 0; i < view.cd.length; i++) {
      const slot = view.cd[i];
      if (slot && (slot as AotView).up) (stack ??= []).push(slot as AotView);
    }
    view.s = view.p = view.rw = view.an = undefined;
    view.c = null;
    if (view.n !== EMPTY) view.n.length = 0;
    if (view.t !== EMPTY) view.t.length = 0;
    if (view.cd !== EMPTY) view.cd.length = 0;
    if (view.rp !== EMPTY) view.rp.length = 0;
  }
}

// ── Conditional `<if>` Helpers ──────────────────────────────────────

const hydrateQueue: unknown[] = [];
let hydrateCursor = 0;
const hydrateRanges: unknown[] = [];
const hydrateStale: Node[] = [];
let drainingHydrate = false;
let activeHydrateViewHook: ((view: AotView) => void) | undefined;

function bufferHydrateStale(nodes: Node[]): void {
  for (let i = 0; i < nodes.length; i++) hydrateStale.push(nodes[i]);
}

/** Iteratively adopt a component's SSR tree and remove stale markers only after full success. */
export function hydrateRoot(host: AotHost, spec: AotRootBlockSpec, root: Node): AotView {
  const created: AotView[] = [];
  if (drainingHydrate) {
    const prevHook = activeHydrateViewHook;
    const nestedHook = (v: AotView): void => { created.push(v); };
    activeHydrateViewHook = nestedHook;
    setHydrateViewHook(nestedHook);
    try {
      return spec.y(host, root, void 0);
    } catch (error) {
      for (let i = created.length - 1; i >= 0; i--) disposeView(host, created[i], 2);
      throw error;
    } finally {
      activeHydrateViewHook = prevHook;
      setHydrateViewHook(prevHook);
    }
  }
  drainingHydrate = true;
  const rootHook = (v: AotView): void => { created.push(v); };
  activeHydrateViewHook = rootHook;
  setHydrateViewHook(rootHook);
  setDeferStaleHook(bufferHydrateStale);
  try {
    const top = spec.y(host, root, void 0);
    while (hydrateCursor < hydrateQueue.length) {
      const kind = hydrateQueue[hydrateCursor++] as number;
      if (kind === 0) {
        const owner = hydrateQueue[hydrateCursor++] as AotView;
        const idx = hydrateQueue[hydrateCursor++] as number;
        const childSpec = hydrateQueue[hydrateCursor++] as AotBlockSpec;
        const h = hydrateQueue[hydrateCursor++] as AotHost;
        const parent = hydrateQueue[hydrateCursor++] as Node;
        const scope = hydrateQueue[hydrateCursor++] as AotScope | undefined;
        const marker = hydrateQueue[hydrateCursor++] as Comment;
        const endMarker = hydrateQueue[hydrateCursor++] as Comment | null;
        const anchor = hydrateQueue[hydrateCursor++] as Comment;
        const child = childSpec.y(h, parent, scope, marker, endMarker);
        child.p = owner;
        owner.cd[idx] = child;
        hydrateRanges.push(0, child, marker, endMarker, anchor);
      } else {
        const rep = hydrateQueue[hydrateCursor++] as AotGeneralRepeat;
        const j = hydrateQueue[hydrateCursor++] as number;
        const h = hydrateQueue[hydrateCursor++] as AotHost;
        const parent = hydrateQueue[hydrateCursor++] as Node;
        const scope = hydrateQueue[hydrateCursor++] as AotScope;
        const start = hydrateQueue[hydrateCursor++] as Node;
        const end = hydrateQueue[hydrateCursor++] as Node | null;
        const child = rep.b.y(h, parent, scope, start, end);
        child.p = rep.o;
        rep.rs[j] = child;
        hydrateRanges.push(1, child, start, end, null);
      }
    }
    // Bottom-up post-order range capture now that every nested repeat/cond view is attached.
    // Pass `staleSet` so soon-to-be-removed descendant SSR markers are excluded from `child.n`.
    const staleSet = new Set<Node>(hydrateStale);
    for (let i = hydrateRanges.length - 5; i >= 0; i -= 5) {
      const kind = hydrateRanges[i] as number;
      const child = hydrateRanges[i + 1] as AotView;
      const start = hydrateRanges[i + 2] as Node;
      const end = hydrateRanges[i + 3] as Node | null;
      const anchor = hydrateRanges[i + 4] as Comment | null;
      child.n = _rn(start, end, child, staleSet);
      if (kind === 0 && anchor) {
        if (child.n.length) {
          staleSet.add(anchor);
          hydrateStale.push(anchor);
        } else {
          child.an = anchor;
        }
      }
    }
    for (let i = 0; i < hydrateStale.length; i++) {
      hydrateStale[i].parentNode?.removeChild(hydrateStale[i]);
    }
    return top;
  } catch (error) {
    for (let i = created.length - 1; i >= 0; i--) disposeView(host, created[i], 2);
    throw error;
  } finally {
    activeHydrateViewHook = undefined;
    setHydrateViewHook(undefined);
    setDeferStaleHook(undefined);
    hydrateQueue.length = hydrateCursor = 0;
    hydrateRanges.length = 0;
    hydrateStale.length = 0;
    drainingHydrate = false;
  }
}

export function _hc(
  host: AotHost,
  owner: AotView,
  idx: number,
  spec: AotBlockSpec,
  condMarkers: readonly (Comment | null)[] | null,
  elements: readonly (Node | undefined)[],
  ssrRoot: Node,
  scope: AotScope | undefined,
  rangeStart: Node | undefined,
  rangeEnd: Node | null,
  parentIdx: number,
  beforeIdx: number,
  stale: Node[],
): void {
  const marker = condMarkers?.[idx * 2];
  const anchor = marker ?? hydrateFallbackAnchor(
    host.ownerDocument, elements, ssrRoot, rangeStart, rangeEnd, parentIdx, beforeIdx,
  );
  if (marker) {
    const endMarker = condMarkers![idx * 2 + 1];
    if (marker.nextSibling !== endMarker) {
      if (drainingHydrate) {
        owner.cd[idx] = anchor;
        hydrateQueue.push(0, owner, idx, spec, host, anchor.parentNode ?? ssrRoot, scope, marker, endMarker, anchor);
        if (endMarker) stale.push(endMarker);
        return;
      }
      const child = spec.y(host, anchor.parentNode ?? ssrRoot, scope, marker, endMarker);
      child.p = owner;
      if (endMarker) stale.push(endMarker);
      owner.cd[idx] = (child.n.length ? stale.push(anchor) : (child.an = anchor), child);
      return;
    }
    if (endMarker) stale.push(endMarker);
  }
  owner.cd[idx] = anchor;
}

const condQueue: unknown[] = [];
let condBase = 0;
let condCursor = 0;
let drainingConds = false;

function runCondStep(
  host: AotHost,
  owner: AotView,
  idx: number,
  truthy: boolean,
  spec: AotBlockSpec,
  requireKnown: boolean,
  cascade: number,
  descendKey: string | undefined,
  full?: boolean,
): void {
  const slot = owner.cd[idx];
  const active = slot && (slot as AotView).up ? (slot as AotView) : undefined;
  if (truthy) {
    if (active) {
      if (cascade) runViewPatch(host, active, active.s, void 0, requireKnown, true);
      else if (descendKey !== void 0) runViewPatch(host, active, active.s, descendKey, requireKnown, full);
      return;
    }
    const anchor = slot as Comment | undefined;
    const container = anchor?.parentNode as (ParentNode & Node) | null;
    if (!anchor || !container) return;
    const child = spec.m(host, owner.s, owner, container);
    owner.cd[idx] = child;
    insertViewBefore(host, anchor.nextSibling, container, child);
    if (child.n.length > 0) {
      swapOwnedRange(owner, anchor, child.n);
      anchor.remove();
    } else {
      child.an = anchor;
    }
  } else if (active) {
    const first = active.n[0];
    const container = first?.parentNode;
    let anchor = active.an;
    if (first && container) {
      container.insertBefore(anchor = host.ownerDocument.createComment(''), first);
      swapOwnedRange(owner, active.n, anchor, lastViewNode(active));
    }
    disposeView(host, active, true);
    owner.cd[idx] = anchor;
  } else if (slot && (slot as Comment).data === MARKER_COND_START) {
    (slot as Comment).data = '';
  }
}

export function _cond(
  host: AotHost,
  owner: AotView,
  idx: number,
  truthy: boolean,
  spec: AotBlockSpec,
  requireKnown: boolean,
  cascade: number,
  descendKey: string | undefined,
  full?: boolean,
): void {
  if (drainingConds) {
    condQueue.push(host, owner, idx, truthy, spec, requireKnown, cascade, descendKey, full);
    return;
  }
  drainingConds = true;
  try {
    runCondStep(host, owner, idx, truthy, spec, requireKnown, cascade, descendKey, full);
    while (condCursor < condQueue.length) {
      const h = condQueue[condCursor++] as AotHost;
      const o = condQueue[condCursor++] as AotView;
      const i = condQueue[condCursor++] as number;
      const t = condQueue[condCursor++] as boolean;
      const sp = condQueue[condCursor++] as AotBlockSpec;
      const rk = condQueue[condCursor++] as boolean;
      const cas = condQueue[condCursor++] as number;
      const dk = condQueue[condCursor++] as string | undefined;
      const fl = condQueue[condCursor++] as boolean | undefined;
      runCondStep(h, o, i, t, sp, rk, cas, dk, fl);
    }
  } finally {
    condQueue.length = condCursor = condBase;
    drainingConds = false;
  }
}

const patchQueue: unknown[] = [];
let patchBase = 0;
let patchCursor = 0;
let drainingPatches = false;

function runViewPatch(
  host: AotHost,
  view: AotView,
  scope: AotScope | undefined,
  k: string | undefined,
  rk: boolean,
  fl?: boolean,
  clearMode?: boolean,
): void {
  if (drainingPatches) {
    patchQueue.push(host, view, scope, k, rk, fl, clearMode);
    return;
  }
  drainingPatches = true;
  try {
    view.up(host, view, scope, k, rk, fl);
    if (clearMode && scope) scope.u = 0;
    while (patchCursor < patchQueue.length) {
      const h = patchQueue[patchCursor++] as AotHost;
      const v = patchQueue[patchCursor++] as AotView;
      const s = patchQueue[patchCursor++] as AotScope | undefined;
      const key = patchQueue[patchCursor++] as string | undefined;
      const req = patchQueue[patchCursor++] as boolean;
      const full = patchQueue[patchCursor++] as boolean | undefined;
      const clr = patchQueue[patchCursor++] as boolean | undefined;
      v.up(h, v, s, key, req, full);
      if (clr && s) s.u = 0;
    }
  } finally {
    patchQueue.length = patchCursor = patchBase;
    drainingPatches = false;
  }
}

export function _dc(host: AotHost, owner: AotView, idx: number, k: string, rk: boolean, fl?: boolean): void {
  const slot = owner.cd[idx];
  if (slot && (slot as AotView).up) runViewPatch(host, slot as AotView, (slot as AotView).s, k, rk, fl);
}

export function _dr(host: AotHost, owner: AotView, idx: number, k: string, rk: boolean, fl?: boolean): void {
  const rep = owner.rp[idx];
  if (rep?.f === 1) {
    for (let i = 0; i < rep.rs.length; i++) {
      const child = rep.rs[i];
      runViewPatch(host, child, child.s, k, rk, fl);
    }
  }
}

// ── Shared Key & LIS Utilities ──────────────────────────────────────

function computeLis(sources: Int32Array, len: number): number[] {
  const tails: number[] = [];
  const prev = new Int32Array(len);
  for (let i = 0; i < len; i++) {
    const val = sources[i];
    if (!val) continue;
    let lo = 0, hi = tails.length;
    while (lo < hi) {
      const mid = (lo + hi) >> 1;
      if (sources[tails[mid]] < val) lo = mid + 1;
      else hi = mid;
    }
    if (lo > 0) prev[i] = tails[lo - 1];
    tails[lo] = i;
  }
  let k = tails.length;
  for (let idx = tails[k - 1]; k > 0; idx = prev[idx]) tails[--k] = idx;
  return tails;
}

function collectKeys(
  items: readonly unknown[],
  keyFn: (item: unknown) => unknown,
  oldKeys: readonly AotKey[],
  nextKeys: AotKey[],
  map: Map<AotKey, number>,
): 0 | 1 | 2 {
  const oldLen = oldKeys.length;
  const newLen = items.length;
  nextKeys.length = newLen;
  let sharedOrder = true;
  try {
    for (let i = 0; i < newLen; i++) {
      const k = keyFn(items[i]);
      if (typeof k !== 'string' && !Number.isFinite(k)) return 0;
      nextKeys[i] = k as AotKey;
      if (i < oldLen && k !== oldKeys[i]) sharedOrder = false;
    }
  } catch {
    return 0;
  }
  if (!sharedOrder || newLen > oldLen) {
    map.clear();
    for (let i = 0; i < newLen; i++) map.set(nextKeys[i], 0);
    const unique = map.size === newLen;
    map.clear();
    if (!unique) return 0;
  }
  return sharedOrder ? 1 : 2;
}

function warnInvalidKey(rep: AotRepeat): void {
  if (rep.w) return;
  rep.w = true;
  console.warn(`[webui] repeat "${pathString(rep.col)}" produced duplicate or invalid key values; using positional reconciliation`);
}

// ── Leaf & General Repeat Constructors + SSR Hydration ──────────────

export function _rf(
  spec: AotLeafSpec,
  keyFn: AotKeyFn,
  container: ParentNode & Node,
  anchor: Comment,
  col: PathSpec,
  scope?: AotScope,
): AotLeafRepeat {
  return { f: 0, b: spec, k: keyFn, c: container, a: anchor, col, s: scope, rs: [], ks: [], nk: [], mp: keyFn ? new Map() : undefined };
}

export function _rg(
  spec: AotBlockSpec,
  itemVar: string,
  keyFn: AotKeyFn,
  container: ParentNode & Node,
  anchor: Comment,
  scope: AotScope | undefined,
  owner: AotView,
  col: PathSpec,
): AotGeneralRepeat {
  return { f: 1, b: spec, iv: itemVar, k: keyFn, c: container, a: anchor, s: scope, o: owner, col, rs: [], ks: [], nk: [], mp: keyFn ? new Map() : undefined };
}

function hydrateRepeatCommon(
  host: AotHost,
  rep: AotRepeat,
  marker: SSRRepeatRange | undefined,
  parent: ParentNode & Node,
  items: readonly unknown[],
  hasCol: boolean,
  stale: Node[],
): void {
  rep.y = hasCol;
  const endMarker = marker?.end ?? null;
  if (endMarker) stale.push(endMarker);
  const itemMarkers = marker?.items ?? EMPTY;
  const count = itemMarkers.length;
  if (!count) return;

  if (rep.f === 0) {
    rep.pr = host.$i(rep.col, rep.s) || undefined;
    const rows = rep.rs;
    rows.length = count;
    let valid = 0;
    for (let j = 0; j < count; j++) {
      const known = hasCol && j < items.length;
      if (!known) host.$us = true;
      const row = rep.b.y(itemMarkers[j], items[j], known);
      if (row) rows[valid++] = row;
      stale.push(itemMarkers[j]);
    }
    rows.length = valid;
  } else {
    const partial = host.$i(rep.col, rep.s);
    const views = rep.rs;
    views.length = count;
    for (let j = 0; j < count; j++) {
      const known = hasCol && j < items.length;
      if (!known) host.$us = true;
      const childScope: AotScope = { n: rep.iv, v: items[j], p: rep.s, b: rep.b, k: known, pr: partial };
      if (drainingHydrate) {
        hydrateQueue.push(1, rep, j, host, parent, childScope, itemMarkers[j], itemMarkers[j + 1] ?? endMarker);
      } else {
        const child = rep.b.y(host, parent, childScope, itemMarkers[j], itemMarkers[j + 1] ?? endMarker);
        child.p = rep.o;
        views[j] = child;
      }
      stale.push(itemMarkers[j]);
    }
  }
  if (rep.k && hasCol && rep.rs.length === items.length && collectKeys(items, rep.k, rep.ks, rep.nk, rep.mp!)) {
    commitKeys(rep);
  }
}

export function _hrf(
  host: AotHost, owner: AotView, idx: number, spec: AotLeafSpec, keyFn: AotKeyFn,
  marker: SSRRepeatRange | undefined, elements: readonly (Node | undefined)[], ssrRoot: Node,
  scope: AotScope | undefined, rs: Node | undefined, re: Node | null,
  parentIdx: number, beforeIdx: number, col: PathSpec, resolved: unknown, stale: Node[],
): void {
  const anchor = marker?.start ?? hydrateFallbackAnchor(host.ownerDocument, elements, ssrRoot, rs, re, parentIdx, beforeIdx);
  const parent = (anchor.parentNode ?? ssrRoot) as ParentNode & Node;
  const rep = _rf(spec, keyFn, parent, anchor, col, scope);
  hydrateRepeatCommon(host, rep, marker, parent, Array.isArray(resolved) ? resolved : EMPTY_ITEMS, host.$k(col, scope), stale);
  owner.rp[idx] = rep;
}

export function _hrg(
  host: AotHost, owner: AotView, idx: number, spec: AotBlockSpec, itemVar: string, keyFn: AotKeyFn,
  marker: SSRRepeatRange | undefined, elements: readonly (Node | undefined)[], ssrRoot: Node,
  scope: AotScope | undefined, rs: Node | undefined, re: Node | null,
  parentIdx: number, beforeIdx: number, col: PathSpec, resolved: unknown, stale: Node[],
): void {
  const anchor = marker?.start ?? hydrateFallbackAnchor(host.ownerDocument, elements, ssrRoot, rs, re, parentIdx, beforeIdx);
  const parent = (anchor.parentNode ?? ssrRoot) as ParentNode & Node;
  const rep = _rg(spec, itemVar, keyFn, parent, anchor, scope, owner, col);
  hydrateRepeatCommon(host, rep, marker, parent, Array.isArray(resolved) ? resolved : EMPTY_ITEMS, host.$k(col, scope), stale);
  owner.rp[idx] = rep;
}

// ── OSR-Friendly Single-Pass Leaf Fast Path ─────────────────────────

const leafDirty = [0, -1, -1, 0, -1];

function markLeafDirty(pos: number): void {
  const c = ++leafDirty[0];
  if (c === 1) leafDirty[1] = pos;
  else if (c === 2) leafDirty[2] = pos;
  if (pos < leafDirty[3]) leafDirty[3] = pos;
  if (pos > leafDirty[4]) leafDirty[4] = pos;
}

function flushLeafDirty(spec: AotLeafSpec, rows: readonly AotLeafRow[], items: readonly unknown[], c: number, d0: number, d1: number, lo: number, hi: number): void {
  if (!c) return;
  if (c === 1) return spec.p(rows[d0], items[d0]);
  if (c === 2) { spec.p(rows[d0], items[d0]); spec.p(rows[d1], items[d1]); return; }
  for (let i = lo; i <= hi; i++) if (!Object.is(rows[i].v, items[i])) spec.p(rows[i], items[i]);
}

function scanLeafRange(rows: readonly AotLeafRow[], oldKeys: readonly AotKey[], items: readonly unknown[], keyFn: (item: unknown) => unknown, from: number, to: number): number {
  for (let i = from; i < to; i++) {
    const item = items[i], k = keyFn(item);
    if (typeof k !== 'string' && !Number.isFinite(k)) return -1;
    if (k !== oldKeys[i]) return i;
    if (!Object.is(rows[i].v, item)) markLeafDirty(i);
  }
  return to;
}

function scanLeafSuffix(rows: readonly AotLeafRow[], oldKeys: readonly AotKey[], items: readonly unknown[], keyFn: (item: unknown) => unknown, start: number, oldLen: number, newLen: number): number {
  let oe = oldLen, ne = newLen;
  while (ne > start) {
    const item = items[ne - 1], k = keyFn(item);
    if (typeof k !== 'string' && !Number.isFinite(k)) return -1;
    if (k !== oldKeys[oe - 1]) return oe;
    if (!Object.is(rows[oe - 1].v, item)) markLeafDirty(ne - 1);
    oe--; ne--;
  }
  return oe;
}

function syncLeafFastKeyed(rep: AotLeafRepeat, items: readonly unknown[], container: ParentNode & Node, keyFn: (item: unknown) => unknown): boolean {
  const rows = rep.rs, oldKeys = rep.ks, oldLen = rows.length, newLen = items.length;
  if (!oldLen || !newLen || newLen > oldLen || oldKeys.length !== oldLen) return false;
  const spec = rep.b;
  const p0 = leafDirty[0], p1 = leafDirty[1], p2 = leafDirty[2], p3 = leafDirty[3], p4 = leafDirty[4];
  leafDirty[0] = 0; leafDirty[1] = -1; leafDirty[2] = -1; leafDirty[3] = newLen; leafDirty[4] = -1;
  let start = 0, oldEnd = oldLen, matched: 0 | 1 | 2 | 3 = 0;
  let c = 0, d0 = -1, d1 = -1, lo = newLen, hi = -1;

  try {
    start = scanLeafRange(rows, oldKeys, items, keyFn, 0, newLen);
    if (start < 0) return false;
    if (start === oldLen && start === newLen) matched = 1;
    else if (newLen < oldLen) {
      oldEnd = scanLeafSuffix(rows, oldKeys, items, keyFn, start, oldLen, newLen);
      if (oldEnd !== oldLen - (newLen - start)) return false;
      matched = 2;
    } else if (oldLen === newLen && start < oldLen - 1) {
      oldEnd = scanLeafSuffix(rows, oldKeys, items, keyFn, start, oldLen, newLen);
      const a = start, b = oldEnd - 1;
      if (oldEnd < 0 || b <= a) return false;
      const itemA = items[a], itemB = items[b], rowA = rows[a], rowB = rows[b];
      const prevA = a > 0 ? rows[a - 1].n : rep.a;
      if (
        keyFn(itemA) !== oldKeys[b] || keyFn(itemB) !== oldKeys[a]
        || !prevA || prevA.nextSibling !== rowA.n || rows[b - 1].n.nextSibling !== rowB.n
        || scanLeafRange(rows, oldKeys, items, keyFn, a + 1, b) !== b
      ) return false;
      if (!Object.is(rowB.v, itemA)) markLeafDirty(a);
      if (!Object.is(rowA.v, itemB)) markLeafDirty(b);
      matched = 3;
    }
    c = leafDirty[0]; d0 = leafDirty[1]; d1 = leafDirty[2]; lo = leafDirty[3]; hi = leafDirty[4];
  } catch {
    return false;
  } finally {
    leafDirty[0] = p0; leafDirty[1] = p1; leafDirty[2] = p2; leafDirty[3] = p3; leafDirty[4] = p4;
  }

  if (matched === 1) { flushLeafDirty(spec, rows, items, c, d0, d1, lo, hi); return true; }
  if (matched === 2) {
    for (let i = start; i < oldEnd; i++) removeLeafNode(rows[i].n);
    if (oldEnd < oldLen) { rows.copyWithin(start, oldEnd, oldLen); oldKeys.copyWithin(start, oldEnd, oldLen); }
    rows.length = oldKeys.length = newLen;
    flushLeafDirty(spec, rows, items, c, d0, d1, lo, hi);
    return true;
  }
  if (matched === 3) {
    const a = start, b = oldEnd - 1, rowA = rows[a], rowB = rows[b];
    const afterA = b > a + 1 ? rowA.n.nextSibling : null, afterB = rowB.n.nextSibling;
    rows[a] = rowB; rows[b] = rowA;
    const tmpK = oldKeys[a]; oldKeys[a] = oldKeys[b]; oldKeys[b] = tmpK;
    _mv(container, rowA.n, afterB);
    if (b > a + 1) _mv(container, rowB.n, afterA);
    flushLeafDirty(spec, rows, items, c, d0, d1, lo, hi);
    return true;
  }
  return false;
}

// ── Unified Positional & Keyed Core (Leaf + General) ────────────────

function createEntry(host: AotHost, rep: AotRepeat, item: unknown, container: ParentNode & Node): AotLeafRow | AotView {
  if (rep.f === 0) return rep.b.m(item);
  return rep.b.m(host, { n: rep.iv, v: item, p: rep.s, b: rep.b, k: true, pr: rep.r }, rep.o, container);
}

function rebindEntry(rep: AotRepeat, entry: AotLeafRow | AotView, item: unknown, full?: boolean): boolean {
  if (rep.f === 0) {
    const row = entry as AotLeafRow;
    if (full || !Object.is(row.v, item)) rep.b.p(row, item);
    return false;
  }
  const view = entry as AotView;
  const s = view.s;
  if (!s) return true;
  const partial = rep.r || undefined;
  const mode: 1 | 2 = full || !s.k ? 2 : 1;
  if (mode > 1 || s.u || rep.b.fs !== 3 || !s.pr !== !partial || !Object.is(s.v, item)) {
    if (mode > (s.u ?? 0)) s.u = mode;
  }
  s.v = item; s.k = true; s.pr = partial;
  return !!s.u;
}

function flushGeneralEntry(host: AotHost, rep: AotGeneralRepeat, view: AotView): void {
  const s = view.s, mode = s ? s.u : 2;
  if (!mode) return;
  runViewPatch(host, view, s, mode < 2 ? rep.iv : void 0, !!rep.r, mode === 2, true);
}

function insertRange(
  host: AotHost,
  rep: AotRepeat,
  ref: Node | null,
  container: ParentNode & Node,
  arr: readonly (AotLeafRow | AotView)[],
  start: number,
  end: number,
): Node | null {
  const count = end - start;
  const frag = count > 1 ? container.ownerDocument!.createDocumentFragment() : null;
  if (rep.f === 0) {
    const lead = (arr[start] as AotLeafRow).n;
    if (frag) {
      for (let i = start; i < end; i++) frag.appendChild((arr[i] as AotLeafRow).n);
      container.insertBefore(frag, ref);
    } else {
      container.insertBefore(lead, ref);
    }
    return lead;
  }
  let lead: AotView | undefined;
  for (let i = start; i < end; i++) {
    const v = arr[i] as AotView;
    lead ??= v.n.length ? v : undefined;
    if (frag) { _rc(v, v.c, container); moveViewBefore(null, frag, v); }
    else insertViewBefore(host, ref, container, v);
  }
  if (frag && lead) host.$b(() => { container.insertBefore(frag, ref); });
  return lead?.n[0] ?? ref;
}

function syncPositional(host: AotHost, rep: AotRepeat, items: readonly unknown[], container: ParentNode & Node, full?: boolean): void {
  const arr = rep.rs as (AotLeafRow | AotView)[];
  const oldLen = arr.length, newLen = items.length;
  if (!newLen) {
    if (oldLen) {
      if (oldLen < 2 || !clearRepeatBulk(host, rep, container)) {
        for (let i = 0; i < oldLen; i++) removeEntry(host, rep, arr[i]);
      }
      arr.length = 0;
    }
    return;
  }
  if (!oldLen && rep.f === 0) {
    const spec = rep.b;
    const frag = newLen > 1 ? container.ownerDocument!.createDocumentFragment() : null;
    const staged = new Array<AotLeafRow>(newLen);
    for (let i = 0; i < newLen; i++) {
      const row = spec.m(items[i]);
      staged[i] = row;
      if (frag) frag.appendChild(row.n);
    }
    arr.length = newLen;
    for (let i = 0; i < newLen; i++) arr[i] = staged[i];
    container.insertBefore(frag ?? staged[0].n, rep.a ? rep.a.nextSibling : container.firstChild);
    return;
  }
  const reuse = Math.min(oldLen, newLen);
  let firstDirty = reuse, lastDirty = -1;
  for (let i = 0; i < reuse; i++) {
    if (rebindEntry(rep, arr[i], items[i], full)) {
      if (i < firstDirty) firstDirty = i;
      lastDirty = i;
    }
  }
  if (newLen > reuse) {
    const addCount = newLen - reuse;
    const staged = new Array<AotLeafRow | AotView>(addCount);
    let created = 0;
    try {
      for (; created < addCount; created++) {
        staged[created] = createEntry(host, rep, items[reuse + created], container);
      }
    } catch (error) {
      if (rep.f === 1) {
        for (let j = 0; j < created; j++) disposeView(host, staged[j] as AotView, false);
      }
      throw error;
    }
    arr.length = newLen;
    for (let i = 0; i < addCount; i++) arr[reuse + i] = staged[i];
  } else if (oldLen > reuse) {
    for (let i = reuse; i < oldLen; i++) removeEntry(host, rep, arr[i]);
    arr.length = reuse;
  }
  if (newLen > reuse) {
    const tail = lastRepeatNode(rep, reuse);
    insertRange(host, rep, tail ? tail.nextSibling : container.firstChild, container, arr, reuse, newLen);
  }
  if (rep.f === 1) for (let i = firstDirty; i <= lastDirty; i++) flushGeneralEntry(host, rep, arr[i] as AotView);
}

function reconcileByKey(host: AotHost, rep: AotRepeat, items: readonly unknown[], container: ParentNode & Node, full?: boolean): void {
  const arr = rep.rs as (AotLeafRow | AotView)[];
  const oldKeys = rep.ks, nextKeys = rep.nk, oldLen = arr.length, newLen = items.length;
  let start = 0, anyDirty = false;
  while (start < oldLen && start < newLen && oldKeys[start] === nextKeys[start]) {
    if (rebindEntry(rep, arr[start], items[start], full)) anyDirty = true;
    start++;
  }
  let oldEnd = oldLen, newEnd = newLen;
  while (oldEnd > start && newEnd > start && oldKeys[oldEnd - 1] === nextKeys[newEnd - 1]) {
    if (rebindEntry(rep, arr[--oldEnd], items[--newEnd], full)) anyDirty = true;
  }
  const suffixLen = oldLen - oldEnd, midNewLen = newEnd - start;
  if (!midNewLen) {
    for (let i = start; i < oldEnd; i++) removeEntry(host, rep, arr[i]);
    if (suffixLen && start !== oldEnd) arr.copyWithin(start, oldEnd, oldLen);
    arr.length = newLen;
    if (anyDirty && rep.f === 1) for (let i = 0; i < newLen; i++) flushGeneralEntry(host, rep, arr[i] as AotView);
    return commitKeys(rep);
  }

  let ref: Node | null = null;
  for (let i = oldEnd; i < oldLen; i++) {
    const node = rep.f === 0 ? (arr[i] as AotLeafRow).n : (arr[i] as AotView).n[0];
    if (node) { ref = node; break; }
  }
  if (!ref) {
    const tail = lastRepeatNode(rep);
    ref = tail ? tail.nextSibling : container.firstChild;
  }

  const map = rep.mp!;
  for (let i = start; i < oldEnd; i++) map.set(oldKeys[i], i);

  // Fast batch insert/replace for leaf rows (`prepend1k`, `replace1k`)
  if (rep.f === 0 && (start === oldEnd || midNewLen > 1)) {
    let pureBatch = true;
    if (oldEnd > start) for (let i = start; i < newEnd; i++) if (map.has(nextKeys[i])) { pureBatch = false; break; }
    if (pureBatch) {
      const spec = rep.b;
      const frag = midNewLen > 1 ? container.ownerDocument!.createDocumentFragment() : null;
      const staged = new Array<AotLeafRow>(midNewLen);
      try {
        for (let i = 0; i < midNewLen; i++) {
          const row = spec.m(items[start + i]);
          staged[i] = row;
          if (frag) frag.appendChild(row.n);
        }
      } finally {
        map.clear();
      }
      if (oldEnd > start) {
        if (oldEnd - start === oldLen && oldLen > 1 && clearRepeatBulk(host, rep, container)) ref = null;
        else for (let i = start; i < oldEnd; i++) removeLeafNode((arr[i] as AotLeafRow).n);
        if (!ref) {
          const tail = lastRepeatNode(rep, start);
          ref = tail ? tail.nextSibling : container.firstChild;
        }
      }
      if (newLen > oldLen) arr.length = newLen;
      if (suffixLen && start + midNewLen !== oldEnd) arr.copyWithin(start + midNewLen, oldEnd, oldLen);
      for (let i = 0; i < midNewLen; i++) arr[start + i] = staged[i];
      arr.length = newLen;
      container.insertBefore(frag ?? staged[0].n, ref);
      return commitKeys(rep);
    }
  }

  const mid = new Array<AotLeafRow | AotView>(midNewLen);
  const sources = new Int32Array(midNewLen);
  let maxOld = -1, moved = false, created = 0;
  try {
    for (; created < midNewLen; created++) {
      const key = nextKeys[start + created], oldIdx = map.get(key);
      if (oldIdx !== undefined) {
        map.delete(key);
        const entry = arr[oldIdx];
        if (rebindEntry(rep, entry, items[start + created], full)) anyDirty = true;
        if (oldIdx < maxOld) moved = true;
        else maxOld = oldIdx;
        sources[created] = oldIdx + 1;
        mid[created] = entry;
      } else {
        mid[created] = createEntry(host, rep, items[start + created], container);
      }
    }
  } catch (error) {
    if (rep.f === 1) {
      for (let j = 0; j < created; j++) {
        if (!sources[j]) disposeView(host, mid[j] as AotView, true);
      }
    }
    map.clear();
    throw error;
  }
  if (map.size) {
    if (map.size === oldLen && oldLen > 1 && clearRepeatBulk(host, rep, container)) ref = null;
    else for (const oldIdx of map.values()) removeEntry(host, rep, arr[oldIdx]);
    map.clear();
  }
  if (suffixLen && start + midNewLen !== oldEnd) {
    if (newLen > oldLen) arr.length = newLen;
    arr.copyWithin(start + midNewLen, oldEnd, oldLen);
  }
  for (let i = 0; i < midNewLen; i++) arr[start + i] = mid[i];
  arr.length = newLen;

  const lis = moved ? computeLis(sources, midNewLen) : undefined;
  let lisIdx = lis ? lis.length - 1 : -1;
  for (let i = midNewLen - 1; i >= 0; i--) {
    const entry = arr[start + i];
    if (lisIdx >= 0 && i === lis![lisIdx]) {
      lisIdx--;
    } else if (!sources[i]) {
      let runStart = i;
      while (runStart > 0 && !sources[runStart - 1]) runStart--;
      ref = insertRange(host, rep, ref, container, arr, start + runStart, start + i + 1);
      i = runStart;
      continue;
    } else if (moved) {
      if (rep.f === 0) _mv(container, (entry as AotLeafRow).n, ref);
      else insertViewBefore(host, ref, container, entry as AotView);
    }
    const first = rep.f === 0 ? (entry as AotLeafRow).n : (entry as AotView).n[0];
    if (first) ref = first;
  }

  if (anyDirty && rep.f === 1) {
    for (let i = 0; i < newLen; i++) {
      if (i < start || i >= start + midNewLen || sources[i - start] > 0) {
        flushGeneralEntry(host, rep, arr[i] as AotView);
      }
    }
  }
  commitKeys(rep);
}

function syncRepeatCore(host: AotHost, rep: AotRepeat, resolved: unknown, full?: boolean): void {
  const container = rep.c;
  if (!container) return;
  const items = Array.isArray(resolved) ? resolved : EMPTY_ITEMS;
  if (!rep.y && rep.rs.length > 0 && !host.$k(rep.col, rep.s)) return;
  rep.y = true;

  const keyFn = rep.k;
  if (rep.f === 0 && !full && keyFn && syncLeafFastKeyed(rep, items, container, keyFn)) return;
  const order = keyFn && items.length ? collectKeys(items, keyFn, rep.ks, rep.nk, rep.mp!) : 0;
  if (order === 2 && rep.ks.length === rep.rs.length) return reconcileByKey(host, rep, items, container, full);
  if (keyFn && !order) {
    if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && items.length) warnInvalidKey(rep);
    clearKeys(rep);
  }
  syncPositional(host, rep, items, container, full);
  if (keyFn && order) rep.rs.length === items.length ? commitKeys(rep) : clearKeys(rep);
}

/** Reconcile a fast monomorphic leaf `<for>` repeat. */
export function _forF(host: AotHost, rep: AotLeafRepeat | undefined, resolved: unknown, full?: boolean): void {
  if (!rep) return;
  const partial = host.$i(rep.col, rep.s);
  if (partial && !host.$x && rep.rs.length > 0) return;
  const wasPartial = !!rep.pr;
  rep.pr = partial || undefined;
  syncRepeatCore(host, rep, resolved, full || (wasPartial && !partial));
}

function hasAncestorItem(scope: AotScope | undefined, item: unknown, block: AotBlockSpec): boolean {
  if (!scope) return false;
  for (let cur: AotScope | undefined = scope; cur; cur = cur.p) {
    if (cur.b === block && Object.is(cur.v, item)) return true;
  }
  return false;
}

function filterAcyclicItems(resolved: unknown, scope: AotScope | undefined, block: AotBlockSpec): unknown {
  if (!scope || !Array.isArray(resolved) || !resolved.length) return resolved;
  let filtered: unknown[] | undefined;
  for (let i = 0; i < resolved.length; i++) {
    const item = resolved[i];
    if (hasAncestorItem(scope, item, block)) {
      if (!filtered) filtered = resolved.slice(0, i);
    } else if (filtered) {
      filtered.push(item);
    }
  }
  return filtered ?? resolved;
}

const repeatQueue: unknown[] = [];
let repeatBase = 0;
let repeatCursor = 0;
let drainingRepeats = false;

/**
 * Isolate a nested custom-element mount from any enclosing parent's active
 * structural queues so the child drains all of its own `<for>`/`<if>`/patch
 * work before `hydratedCallback()` and `$whenRendered()` observe completion.
 */
export function withIsolatedStructuralQueues<T>(fn: () => T): T {
  if (!drainingRepeats && !drainingConds && !drainingPatches) return fn();
  const prevDR = drainingRepeats, prevRB = repeatBase, prevRC = repeatCursor, prevRL = repeatQueue.length;
  const prevDC = drainingConds, prevCB = condBase, prevCC = condCursor, prevCL = condQueue.length;
  const prevDP = drainingPatches, prevPB = patchBase, prevPC = patchCursor, prevPL = patchQueue.length;
  drainingRepeats = drainingConds = drainingPatches = false;
  repeatBase = repeatCursor = prevRL;
  condBase = condCursor = prevCL;
  patchBase = patchCursor = prevPL;
  try {
    return fn();
  } finally {
    repeatQueue.length = prevRL;
    drainingRepeats = prevDR; repeatBase = prevRB; repeatCursor = prevRC;
    condQueue.length = prevCL;
    drainingConds = prevDC; condBase = prevCB; condCursor = prevCC;
    patchQueue.length = prevPL;
    drainingPatches = prevDP; patchBase = prevPB; patchCursor = prevPC;
  }
}

function runGeneralRepeat(
  host: AotHost,
  rep: AotGeneralRepeat,
  resolved: unknown,
  full?: boolean,
): void {
  const prevRelaxed = host.$x;
  host.$x = false;
  rep.r = host.$i(rep.col, rep.s);
  try {
    syncRepeatCore(host, rep, filterAcyclicItems(resolved, rep.s, rep.b), full);
  } finally {
    host.$x = prevRelaxed;
  }
}

/** Reconcile a general structural `<for>` repeat iteratively with ancestor-cycle protection. */
export function _forG(host: AotHost, rep: AotGeneralRepeat | undefined, resolved: unknown, full?: boolean): void {
  if (!rep) return;
  if (drainingRepeats) {
    repeatQueue.push(host, rep, resolved, full);
    return;
  }
  drainingRepeats = true;
  try {
    runGeneralRepeat(host, rep, resolved, full);
    while (repeatCursor < repeatQueue.length) {
      const h = repeatQueue[repeatCursor++] as AotHost;
      const r = repeatQueue[repeatCursor++] as AotGeneralRepeat;
      const items = repeatQueue[repeatCursor++];
      const fl = repeatQueue[repeatCursor++] as boolean | undefined;
      runGeneralRepeat(h, r, items, fl);
    }
  } finally {
    repeatQueue.length = repeatCursor = repeatBase;
    drainingRepeats = false;
  }
}
