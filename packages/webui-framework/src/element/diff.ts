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

import { collectItemMarkers, MARKER_COND_START, MARKER_REPEAT_START, type SSRRepeatRange } from './markers.js';
import { pathString } from './path.js';
import { lazyAotEngine } from './lazy-contract.js';
import {
  _clf,
  _cn,
  _els,
  _evs,
  _ft,
  _ms,
  _mv,
  _r,
  _rm,
  _sk,
  _ssi,
  _t,
  _U,
  _vw,
  EMPTY,
  hydrateFallbackAnchor,
  removeNodes,
  setDeferStaleHook,
  setHydrateViewHook,
  withRenderRemoval,
} from './dom.js';
import { aotVirtualEngine } from '../virtual-contract.js';
import type {
  AotBlockDef,
  AotBlockSpec,
  AotComponentSpec,
  AotGeneralRepeat,
  AotHost,
  AotHtmlBox,
  AotKey,
  AotKeyFn,
  AotLeafRepeat,
  AotLeafRow,
  AotLeafSpec,
  AotPatchFn,
  AotRepeat,
  AotRootBlockSpec,
  AotScope,
  AotView,
} from './aot-types.js';
import type { PathSpec, VirtualPlanV1 } from '../template-types.js';

declare const __WEBUI_FEATURES__: number | undefined;

declare const __WEBUI_DEV__: boolean;

const EMPTY_ITEMS: readonly unknown[] = [];
let warnedMissingVirtual = false;
const _noop: AotPatchFn = () => {};
let virtualFallbackHydrate:
  | ((
    host: AotHost,
    rep: AotRepeat,
    endMarker: Node | null,
    itemMarkers: readonly Comment[],
    parent: ParentNode & Node,
    items: readonly unknown[],
    hasCol: boolean,
    stale: Node[],
  ) => Node | null | false)
  | undefined;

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
    for (const r of cur.rp) if (r.a === start) return r;
    for (const slot of cur.cd) {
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
    const p = last.parentNode;
    if (rep.ve) return rep.ve.parentNode === p ? rep.ve : last;
    if (rep.f === 0) {
      const tail = rep.rs[rep.rs.length - 1]?.n;
      return tail?.parentNode === p ? tail : last;
    }
    cur = lastNonEmptyView(rep.rs, rep.rs.length, p);
  }
  return last;
}

function lastRepeatNode(rep: AotRepeat, count = rep.rs.length): Node | null {
  const p = rep.a ? rep.a.parentNode : rep.c;
  if (rep.ve) return rep.ve.parentNode === p ? rep.ve : rep.a;
  if (rep.f === 0) {
    while (count--) if (rep.rs[count].n.parentNode === p) return rep.rs[count].n;
    return rep.a;
  }
  const v = lastNonEmptyView(rep.rs, count, p);
  return v ? lastViewNode(v) : rep.a;
}

function advanceRepeat(owner: AotView | undefined, node: Node, parent: Node | null): Node {
  if (owner && node.nodeType === 8) {
    const rep = findRootRepeat(owner, node);
    const tail = rep && lastRepeatNode(rep);
    if (tail && tail.parentNode === parent) return tail;
  }
  return node;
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
  const skip = owner && (owner.rp.length || owner.cd.length) ? owner : undefined;
  const parent = start.parentNode;
  let count = 0;
  let n0: Node | undefined;
  let n1: Node | undefined;
  for (let node: Node | null = first; node && node !== end; node = node.nextSibling) {
    if (stale?.has(node)) continue;
    if (count === 0) n0 = node;
    else if (count === 1) n1 = node;
    count++;
    node = advanceRepeat(skip, node, parent);
  }
  if (!count) return [];
  if (count === 1) return [n0!];
  if (count === 2) return [n0!, n1!];
  const out = new Array<Node>(count);
  let i = 0;
  for (let node: Node | null = first; node && node !== end; node = node.nextSibling) {
    if (stale?.has(node)) continue;
    out[i++] = node;
    node = advanceRepeat(skip, node, parent);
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
    for (const rep of cur.rp) {
      if (rep.c === prev) rep.c = next;
      if (rep.f === 1) {
        if (rep.vst) stack.push(rep.vst);
        for (const child of rep.rs) stack.push(child);
      }
    }
    for (const slot of cur.cd) if (slot && (slot as AotView).up) stack.push(slot as AotView);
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

export function insertViewBefore(host: AotHost, ref: Node | null, container: ParentNode & Node, view: AotView): void {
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
  const len = rep.rs.length;
  if (!len || container.nodeType !== 1) return false;
  const first = rep.f === 0 ? rep.rs[0].n : rep.rs[0].n[0];
  const last = rep.f === 0 ? rep.rs[len - 1].n : lastViewNode(rep.rs[len - 1]);
  const lead = container.firstChild;
  const hasLead = !!(a && keepLead && lead && lead !== a && lead.nodeType === 8 && lead.nextSibling === a);
  if (a ? ((a !== lead && !hasLead) || a.nextSibling !== first) : lead !== first) return false;
  if (last !== container.lastChild) return false;
  const wipe = (): void => {
    container.textContent = '';
    if (hasLead) container.appendChild(lead!);
    if (a) container.appendChild(a);
  };
  if (rep.f === 0) {
    wipe();
  } else {
    for (let i = 0; i < len; i++) disposeView(host, rep.rs[i], 2);
    if (typeof window < 'u') window.__webuiCaptureStyles?.([container]);
    withRenderRemoval(a ?? container, a ? null : container, wipe);
  }
  return true;
}

const rmLeaf = (el: Element): void => { el.parentNode?.removeChild(el); };

export function removeEntry(host: AotHost, rep: AotRepeat, entry: AotLeafRow | AotView): void {
  if (rep.f === 0) rmLeaf((entry as AotLeafRow).n);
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
    for (const rep of view.rp) {
      if (!rep) continue;
      if (rep.vh && aotVirtualEngine) {
        aotVirtualEngine.dispose(host, rep, remove);
        rep.vh = undefined;
      } else if (!(remove === true && rep.rs.length > 1 && rep.c && (rep.f === 0 || rep.c === view.c) && clearRepeatBulk(host, rep, rep.c, true))) {
        if (rep.f === 0) {
          if (remove === true) for (const row of rep.rs) if (row) rmLeaf(row.n);
        } else {
          for (const child of rep.rs) if (child) (stack ??= []).push(child);
        }
      }
      rep.rs.length = 0;
      clearKeys(rep);
      rep.c = rep.a = null;
      rep.s = rep.vs = undefined;
      if (rep.f === 1) rep.vst = undefined;
    }
    if (remove === true) removeNodes(view.n);
    for (const slot of view.cd) {
      if (slot && (slot as AotView).up) {
        (stack ??= []).push(slot as AotView);
      } else if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128))
        && slot
      ) {
        lazyAotEngine?.c(slot as Comment, remove === true);
      }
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
const hydratePost: Array<() => void> = [];
let drainingHydrate = false;
let activeHydrateViewHook: ((view: AotView) => void) | undefined;

export function registerHydratedRange(view: AotView, start: Node, end: Node | null): void {
  if (drainingHydrate) hydrateRanges.push(1, view, start, end, null);
}

export function afterHydrateRoot(cb: () => void): void {
  if (drainingHydrate) hydratePost.push(cb);
  else cb();
}

function bufferHydrateStale(nodes: Node[]): void {
  for (let i = 0; i < nodes.length; i++) hydrateStale.push(nodes[i]);
}

/** Iteratively adopt a component's SSR tree and remove stale markers only after full success. */
export function hydrateRoot(host: AotHost, spec: AotRootBlockSpec, root: Node): AotView {
  const created: AotView[] = [];
  const nested = drainingHydrate;
  const prevHook = activeHydrateViewHook;
  const hook = (v: AotView): void => { created.push(v); };
  activeHydrateViewHook = hook;
  setHydrateViewHook(hook);
  if (!nested) {
    drainingHydrate = true;
    setDeferStaleHook(bufferHydrateStale);
  }
  try {
    const top = spec.y(host, root, void 0);
    if (nested) return top;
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
    const post = hydratePost.length ? hydratePost.splice(0) : undefined;
    drainingHydrate = false;
    if (post) for (let i = 0; i < post.length; i++) post[i]();
    return top;
  } catch (error) {
    for (let i = created.length - 1; i >= 0; i--) disposeView(host, created[i], 2);
    throw error;
  } finally {
    activeHydrateViewHook = prevHook;
    setHydrateViewHook(prevHook);
    if (!nested) {
      setDeferStaleHook(undefined);
      hydrateQueue.length = hydrateCursor = 0;
      hydrateRanges.length = 0;
      hydrateStale.length = 0;
      hydratePost.length = 0;
      drainingHydrate = false;
    }
  }
}

function mountLazyBranch(
  host: AotHost,
  owner: AotView,
  idx: number,
  anchor: Comment,
  scope: AotScope | undefined,
  block: AotBlockSpec,
  end: Comment | null,
  rk: boolean,
  cas: number,
  dk: string | undefined,
  fl: boolean | undefined,
): void {
  if (owner.cd[idx] !== anchor || !anchor.parentNode) return;
  const parent = anchor.parentNode as ParentNode & Node;
  if (end && anchor.nextSibling !== end) {
    const child = block.y(host, parent, scope, anchor, end);
    child.p = owner;
    end.remove();
    if (child.n.length) { swapOwnedRange(owner, anchor, child.n); anchor.remove(); }
    else child.an = anchor;
    owner.cd[idx] = child;
    if (cas) runViewPatch(host, child, child.s, void 0, rk, true);
    else if (dk !== void 0) runViewPatch(host, child, child.s, dk, rk, fl);
    return;
  }
  if (end && end.parentNode) end.remove();
  const child = block.m(host, scope, owner, parent);
  owner.cd[idx] = child;
  insertViewBefore(host, anchor.nextSibling, parent, child);
  if (child.n.length > 0) { swapOwnedRange(owner, anchor, child.n); anchor.remove(); }
  else child.an = anchor;
}

export function _hc(
  host: AotHost,
  owner: AotView,
  idx: number,
  spec: AotBlockSpec | string,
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
      if (
        (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128))
        && typeof spec === 'string'
      ) {
        const resolved = lazyAotEngine?.g(spec);
        if (!resolved) {
          lazyAotEngine?.h(
            host, owner, idx, anchor, endMarker, spec,
            (b, e, rk, cas, dk, fl) => mountLazyBranch(host, owner, idx, anchor, scope, b, e, rk, cas, dk, fl),
          );
          return;
        }
        spec = resolved;
      }
      if (typeof spec === 'string') return;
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

/** Batch conditional SSR hydration helper for blocks with >= 3 conditionals. */
export function _hcs(
  host: AotHost,
  owner: AotView,
  condMarkers: readonly (Comment | null)[] | null,
  elements: readonly (Node | undefined)[],
  ssrRoot: Node,
  scope: AotScope | undefined,
  rangeStart: Node | undefined,
  rangeEnd: Node | null,
  stale: Node[],
  entries: readonly (AotBlockSpec | string | number)[],
): void {
  for (let i = 0, idx = 0; i < entries.length; i += 3, idx++) {
    _hc(
      host, owner, idx,
      entries[i] as AotBlockSpec | string,
      condMarkers, elements, ssrRoot, scope, rangeStart, rangeEnd,
      entries[i + 1] as number,
      entries[i + 2] as number,
      stale,
    );
  }
}

type QueueState = [items: unknown[], base: number, cursor: number, draining: number];
const condQ: QueueState = [[], 0, 0, 0];

function runCondStep(
  host: AotHost,
  owner: AotView,
  idx: number,
  truthy: boolean,
  spec: AotBlockSpec | string,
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
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128))
      && typeof spec === 'string'
    ) {
      if (lazyAotEngine?.t(
        host, owner, idx, anchor, spec, requireKnown, cascade, descendKey, full,
        (b, e, rk, cas, dk, fl) => mountLazyBranch(host, owner, idx, anchor, owner.s, b, e, rk, cas, dk, fl),
      )) return;
      const resolved = lazyAotEngine?.g(spec);
      if (!resolved) return;
      spec = resolved;
    }
    if (typeof spec === 'string') return;
    const child = spec.m(host, owner.s, owner, container);
    owner.cd[idx] = child;
    insertViewBefore(host, anchor.nextSibling, container, child);
    if (child.n.length > 0) {
      swapOwnedRange(owner, anchor, child.n);
      anchor.remove();
    } else {
      child.an = anchor;
    }
    if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) && spec.lz) {
      lazyAotEngine?.a(host, spec.lz);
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
  } else if (slot) {
    if (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) {
      lazyAotEngine?.c(slot as Comment, true);
    }
    if (
      (typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 64))
      && (slot as Comment).data === MARKER_COND_START
    ) (slot as Comment).data = '';
  }
}

export function _cond(
  host: AotHost,
  owner: AotView,
  idx: number,
  truthy: boolean,
  spec: AotBlockSpec | string,
  requireKnown: boolean,
  cascade?: boolean | number,
  descendKey?: string,
  full?: boolean,
): void {
  let cas = cascade ? 1 : 0;
  let fl = full === void 0 ? !!cas : full;
  const q = condQ[0];
  if (condQ[3]) {
    q.push(host, owner, idx, truthy, spec, requireKnown, cas, descendKey, fl);
    return;
  }
  condQ[3] = 1;
  try {
    for (;;) {
      runCondStep(host, owner, idx, truthy, spec, requireKnown, cas, descendKey, fl);
      let c = condQ[2];
      if (c >= q.length) break;
      condQ[2] = c + 9;
      host = q[c++] as AotHost;
      owner = q[c++] as AotView;
      idx = q[c++] as number;
      truthy = q[c++] as boolean;
      spec = q[c++] as AotBlockSpec | string;
      requireKnown = q[c++] as boolean;
      cas = q[c++] as number;
      descendKey = q[c++] as string | undefined;
      fl = q[c] as boolean;
    }
  } finally {
    q.length = condQ[2] = condQ[1];
    condQ[3] = 0;
  }
}

const patchQ: QueueState = [[], 0, 0, 0];

function runViewPatch(
  h: AotHost,
  v: AotView,
  s: AotScope | undefined,
  k: string | undefined,
  rk: boolean,
  fl?: boolean,
  cm?: boolean,
): void {
  const q = patchQ[0];
  if (patchQ[3]) {
    q.push(h, v, s, k, rk, fl, cm);
    return;
  }
  patchQ[3] = 1;
  try {
    for (;;) {
      if (!h.$us || _sk(s)) v.up(h, v, s, k, rk, fl);
      if (cm && s) s.u = 0;
      let c = patchQ[2];
      if (c >= q.length) break;
      patchQ[2] = c + 7;
      h = q[c++] as AotHost;
      v = q[c++] as AotView;
      s = q[c++] as AotScope | undefined;
      k = q[c++] as string | undefined;
      rk = q[c++] as boolean;
      fl = q[c++] as boolean | undefined;
      cm = q[c] as boolean | undefined;
    }
  } finally {
    q.length = patchQ[2] = patchQ[1];
    patchQ[3] = 0;
  }
}

export function _dc(host: AotHost, owner: AotView, idx: number, k: string, rk: boolean, fl?: boolean): void {
  const slot = owner.cd[idx];
  if (slot && (slot as AotView).up) runViewPatch(host, slot as AotView, (slot as AotView).s, k, rk, fl);
  else if ((typeof __WEBUI_FEATURES__ === 'undefined' || (__WEBUI_FEATURES__ & 128)) && slot) {
    lazyAotEngine?.u(slot as Comment, rk, k, fl);
  }
}

export function _dr(host: AotHost, owner: AotView, idx: number, k: string, rk: boolean, fl?: boolean): void {
  const rep = owner.rp[idx];
  if (rep?.f === 1) {
    if (rep.vst) runViewPatch(host, rep.vst, rep.vst.s, k, rk, fl);
    for (let i = 0; i < rep.rs.length; i++) {
      const child = rep.rs[i];
      runViewPatch(host, child, child.s, k, rk, fl);
    }
  }
}

/** O(popcount) bitmask descent dispatcher reading key names directly from `host.$s.dk`. */
export function _dd(
  host: AotHost,
  owner: AotView,
  mask: number,
  slot: number,
  rk: boolean,
  fl?: boolean,
): void {
  const dk = (host as unknown as { $s?: AotComponentSpec }).$s?.dk;
  if (!dk) return;
  while (mask) {
    const bit = mask & -mask;
    mask ^= bit;
    const key = dk[31 - Math.clz32(bit)];
    if (slot < 0) _dr(host, owner, ~slot, key, rk, fl);
    else _dc(host, owner, slot, key, rk, fl);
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
  rows?: readonly (AotLeafRow | AotView)[],
  isLeaf?: boolean,
): 0 | 1 | 2 {
  const oldLen = oldKeys.length;
  const newLen = items.length;
  nextKeys.length = newLen;
  const canReuse = rows && oldLen > 0 && oldLen === rows.length;
  const leafRows = canReuse && isLeaf ? (rows as readonly AotLeafRow[]) : undefined;
  const viewRows = canReuse && !isLeaf ? (rows as readonly AotView[]) : undefined;
  let oldEnd = oldLen;
  let newEnd = newLen;
  let readAny = false;
  let sufInc = true;
  if (leafRows) {
    while (oldEnd > 0 && newEnd > 0 && Object.is(leafRows[oldEnd - 1].v, items[newEnd - 1])) {
      const k = oldKeys[--oldEnd];
      sufInc &&= typeof k === 'number' && (newEnd === newLen || k < (nextKeys[newEnd] as number));
      nextKeys[--newEnd] = k;
    }
  } else if (viewRows) {
    while (oldEnd > 0 && newEnd > 0 && Object.is(viewRows[oldEnd - 1].s?.v, items[newEnd - 1])) {
      const k = oldKeys[--oldEnd];
      sufInc &&= typeof k === 'number' && (newEnd === newLen || k < (nextKeys[newEnd] as number));
      nextKeys[--newEnd] = k;
    }
  }
  let sharedOrder = newEnd === newLen || oldLen === newLen;
  let increasing = true;
  try {
    if (leafRows) {
      for (let i = 0; i < newEnd; i++) {
        let k: unknown;
        if (i < oldEnd && Object.is(leafRows[i].v, items[i])) {
          k = oldKeys[i];
        } else {
          readAny = true;
          k = keyFn(items[i]);
          if (typeof k !== 'string' && !Number.isFinite(k)) return 0;
        }
        if (i < oldLen && k !== oldKeys[i]) sharedOrder = false;
        increasing &&= typeof k === 'number' && (!i || k > (nextKeys[i - 1] as number));
        nextKeys[i] = k as AotKey;
      }
    } else {
      for (let i = 0; i < newEnd; i++) {
        let k: unknown;
        if (viewRows && i < oldEnd && Object.is(viewRows[i].s?.v, items[i])) {
          k = oldKeys[i];
        } else {
          readAny = true;
          k = keyFn(items[i]);
          if (typeof k !== 'string' && !Number.isFinite(k)) return 0;
        }
        if (i < oldLen && k !== oldKeys[i]) sharedOrder = false;
        increasing &&= typeof k === 'number' && (!i || k > (nextKeys[i - 1] as number));
        nextKeys[i] = k as AotKey;
      }
    }
  } catch {
    return 0;
  }
  const disjoint = increasing && (
    newEnd === newLen
    || (sufInc && (
      !newEnd
      || (nextKeys[newEnd - 1] as number) < (nextKeys[newEnd] as number)
      || (nextKeys[0] as number) > (nextKeys[newLen - 1] as number)
    ))
  );
  if (!disjoint && readAny && (!sharedOrder || newLen > oldLen)) {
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
  anchor: Comment | null,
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
  anchor: Comment | null,
  scope: AotScope | undefined,
  owner: AotView,
  col: PathSpec,
): AotGeneralRepeat {
  return { f: 1, b: spec, iv: itemVar, k: keyFn, c: container, a: anchor, s: scope, o: owner, col, rs: [], ks: [], nk: [], mp: keyFn ? new Map() : undefined };
}

function hydrateVirtualFallback(
  host: AotHost,
  rep: AotRepeat,
  endMarker: Node | null,
  itemMarkers: readonly Comment[],
  parent: ParentNode & Node,
  items: readonly unknown[],
  hasCol: boolean,
  stale: Node[],
): Node | null | false {
  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && !warnedMissingVirtual) {
    warnedMissingVirtual = true;
    console.warn(
      `[WebUI] <${host.localName}> uses virtualized <for>, but ` +
      "'@microsoft/webui-framework/virtual.js' was not imported before startRuntime(). " +
      'Falling back to ordinary repeat rendering.',
    );
  }
  const anchor = rep.a;
  if (endMarker) stale.push(endMarker);
  if (anchor && endMarker && anchor.nextSibling?.nodeType === 1) {
    const direct = !hasCol && itemMarkers[0]?.parentNode === parent;
    const stop = direct ? itemMarkers[0] : endMarker;
    const nodes: Node[] = [];
    for (let cur: Node | null = anchor.nextSibling; cur && cur !== stop; cur = cur.nextSibling) nodes.push(cur);
    if (direct) {
      const bot = endMarker.previousSibling;
      if (bot) { stale.push(bot); endMarker = bot; }
      stale.push(...nodes);
    } else if (hasCol) {
      stale.push(...nodes);
      rep.y = true;
      afterHydrateRoot(() => { syncRepeatCore(host, rep, items, true); });
      return false;
    } else {
      const staleRows = nodes.splice(1, Math.max(0, nodes.length - 2));
      stale.push(...nodes);
      rep.y = false;
      if (staleRows.length) {
        if (rep.f === 0) {
          for (const n of staleRows) {
            if (n.nodeType === 1) {
              rep.rs.push({ n: n as Element, v: _U });
              if (rep.k) rep.ks.push(Symbol() as unknown as AotKey);
            }
          }
        } else {
          rep.rs.push({ p: rep.o, c: parent, n: staleRows, t: EMPTY, cd: EMPTY, rp: EMPTY, up: _noop });
          if (rep.k) rep.ks.push(Symbol() as unknown as AotKey);
        }
      }
      return false;
    }
  }
  return endMarker;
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
  if (rep.vp && aotVirtualEngine?.hydrate(host, rep, marker, items, hasCol, stale)) return;
  let endMarker: Node | null = marker?.end ?? null;
  const itemMarkers = marker?.items ?? EMPTY;
  if (rep.vp && virtualFallbackHydrate) {
    const nextEnd = virtualFallbackHydrate(host, rep, endMarker, itemMarkers, parent, items, hasCol, stale);
    if (nextEnd === false) return;
    endMarker = nextEnd;
  } else if (endMarker) {
    stale.push(endMarker);
  }
  rep.y = hasCol;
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

function resolveHydrateRepeatTarget(
  host: AotHost,
  marker: SSRRepeatRange | undefined,
  elements: readonly (Node | undefined)[],
  ssrRoot: Node,
  rs: Node | undefined,
  re: Node | null,
  parentIdx: number,
  beforeIdx: number,
  stale: Node[],
): [ParentNode & Node, Comment | null] | undefined {
  if (beforeIdx < 0) {
    if (marker?.start) stale.push(marker.start);
    const parent = (marker?.start?.parentNode ?? (parentIdx ? elements[parentIdx] : ssrRoot)) as (ParentNode & Node) | undefined;
    return parent ? [parent, null] : undefined;
  }
  const anchor = marker?.start ?? hydrateFallbackAnchor(host.ownerDocument, elements, ssrRoot, rs, re, parentIdx, beforeIdx);
  return [(anchor.parentNode ?? ssrRoot) as ParentNode & Node, anchor];
}

export function _hrf(
  host: AotHost, owner: AotView, idx: number, spec: AotLeafSpec, keyFn: AotKeyFn,
  marker: SSRRepeatRange | undefined, elements: readonly (Node | undefined)[], ssrRoot: Node,
  scope: AotScope | undefined, rs: Node | undefined, re: Node | null,
  parentIdx: number, beforeIdx: number, col: PathSpec, resolved: unknown, stale: Node[],
  vp?: VirtualPlanV1, vs?: Element | null, vsk?: (host: AotHost, scope: AotScope) => boolean,
  hasCol?: boolean,
): void {
  const target = resolveHydrateRepeatTarget(host, marker, elements, ssrRoot, rs, re, parentIdx, beforeIdx, stale);
  if (!target) return;
  const rep = _rf(spec, keyFn, target[0], target[1], col, scope);
  if (vp) { rep.vp = vp; if (vs) rep.vs = vs; if (vsk) rep.vsk = vsk; }
  hydrateRepeatCommon(host, rep, marker, target[0], Array.isArray(resolved) ? resolved : EMPTY_ITEMS, hasCol ?? host.$k(col, scope), stale);
  owner.rp[idx] = rep;
}

/** Extract inner `<!--wr-->` range from a fused `<if><for>` SSR `<!--wc-->`..`<!--/wc-->` pair. */
export function _ufc(
  cStart: Comment | null | undefined,
  cEnd: Comment | null | undefined,
  stale: Node[],
): SSRRepeatRange | undefined {
  if (cEnd) stale.push(cEnd);
  if (!cStart) return undefined;
  if (cStart.nextSibling !== cEnd) {
    for (let cur = cStart.nextSibling; cur && cur !== cEnd; cur = cur.nextSibling) {
      if (cur.nodeType === 8 && (cur as Comment).data === MARKER_REPEAT_START) {
        stale.push(cStart);
        return collectItemMarkers(cur as Comment);
      }
    }
  }
  cStart.data = '';
  return { start: cStart, items: EMPTY, end: null };
}

export function _hrg(
  host: AotHost, owner: AotView, idx: number, spec: AotBlockSpec, itemVar: string, keyFn: AotKeyFn,
  marker: SSRRepeatRange | undefined, elements: readonly (Node | undefined)[], ssrRoot: Node,
  scope: AotScope | undefined, rs: Node | undefined, re: Node | null,
  parentIdx: number, beforeIdx: number, col: PathSpec, resolved: unknown, stale: Node[],
  vp?: VirtualPlanV1, vs?: Element | null, vsk?: (host: AotHost, scope: AotScope) => boolean,
): void {
  const target = resolveHydrateRepeatTarget(host, marker, elements, ssrRoot, rs, re, parentIdx, beforeIdx, stale);
  if (!target) return;
  const rep = _rg(spec, itemVar, keyFn, target[0], target[1], scope, owner, col);
  if (vp) { rep.vp = vp; if (vs) rep.vs = vs; if (vsk) rep.vsk = vsk; }
  hydrateRepeatCommon(host, rep, marker, target[0], Array.isArray(resolved) ? resolved : EMPTY_ITEMS, host.$k(col, scope), stale);
  owner.rp[idx] = rep;
}

// ── OSR-Friendly Single-Pass Leaf Fast Path ─────────────────────────

function syncLeafFastKeyed(
  rep: AotLeafRepeat,
  items: readonly unknown[],
  container: ParentNode & Node,
  keyFn: (item: unknown) => unknown,
): boolean {
  const rows = rep.rs, oldKeys = rep.ks, oldLen = rows.length, len = items.length;
  const gap = oldLen - len;
  if (!len || gap < 0 || oldKeys.length !== oldLen) return false;
  let i = 0;
  while (i < len && Object.is(rows[i].v, items[i])) i++;
  if (i === len && !gap) return true;
  let a = len, b = -1, count = 0, lo = len, hi = -1;
  try {
    for (; i < len; i++) {
      const item = items[i];
      let old = i < a ? i : i === b ? a : i + gap;
      if (Object.is(rows[old].v, item)) continue;
      const k = keyFn(item);
      if (typeof k !== 'string' && !Number.isFinite(k)) return false;
      if (k !== oldKeys[old]) {
        if (a !== len) return false;
        a = i;
        old = gap ? old + gap : (b = oldKeys.indexOf(k as AotKey, i + 1));
        if (old < 0 || k !== oldKeys[old]) return false;
        if (Object.is(rows[old].v, item)) continue;
      }
      if (!count++) lo = i;
      hi = i;
    }
  } catch {
    return false;
  }

  if (b >= 0) {
    const rowA = rows[a], rowB = rows[b];
    const okA = a > 0
      ? rows[a - 1].n.nextSibling === rowA.n
      : rep.a ? rep.a.nextSibling === rowA.n : container.firstChild === rowA.n;
    if (!okA || rows[b - 1].n.nextSibling !== rowB.n) return false;
    const afterA = b > a + 1 ? rowA.n.nextSibling : null, afterB = rowB.n.nextSibling;
    rows[a] = rowB; rows[b] = rowA;
    const tmpK = oldKeys[a]; oldKeys[a] = oldKeys[b]; oldKeys[b] = tmpK;
    _mv(container, rowA.n, afterB);
    if (b > a + 1) _mv(container, rowB.n, afterA);
  } else if (gap) {
    for (let i = a; i < a + gap; i++) rmLeaf(rows[i].n);
    if (a + gap < oldLen) {
      rows.copyWithin(a, a + gap, oldLen);
      oldKeys.copyWithin(a, a + gap, oldLen);
    }
    rows.length = oldKeys.length = len;
  }

  if (count) {
    const p = rep.b.p;
    if (count === 1) p(rows[lo], items[lo]);
    else if (count === 2) { p(rows[lo], items[lo]); p(rows[hi], items[hi]); }
    else for (let i = lo; i <= hi; i++) if (!Object.is(rows[i].v, items[i])) p(rows[i], items[i]);
  }
  return true;
}

// ── Unified Positional & Keyed Core (Leaf + General) ────────────────

export function createEntry(host: AotHost, rep: AotRepeat, item: unknown, container: ParentNode & Node): AotLeafRow | AotView {
  return rep.f === 0
    ? rep.b.m(item)
    : rep.b.m(host, { n: rep.iv, v: item, p: rep.s, b: rep.b, k: true, pr: rep.r }, rep.o, container);
}

export function rebindEntry(rep: AotRepeat, entry: AotLeafRow | AotView, item: unknown, full?: boolean): boolean {
  if (rep.f === 0) {
    if (full || !Object.is((entry as AotLeafRow).v, item)) rep.b.p(entry as AotLeafRow, item);
    return false;
  }
  const s = (entry as AotView).s;
  if (!s) return true;
  const partial = rep.r || undefined;
  const mode: 1 | 2 = full || !s.k ? 2 : 1;
  if (mode > (s.u ?? 0) && (mode > 1 || rep.b.fs !== 3 || !s.pr !== !partial || !Object.is(s.v, item))) s.u = mode;
  s.v = item; s.k = true; s.pr = partial;
  return !!s.u;
}

export function flushGeneralEntry(host: AotHost, rep: AotGeneralRepeat, view: AotView): void {
  const s = view.s, mode = s ? s.u : 2;
  if (mode) {
    runViewPatch(
      host, view, s, mode < 2 ? rep.iv : void 0,
      !!(rep.r || (host as unknown as { $gu?: boolean }).$gu), mode === 2, true,
    );
  }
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
    const m = rep.b.m;
    const frag = newLen > 1 ? container.ownerDocument!.createDocumentFragment() : null;
    arr.length = newLen;
    try {
      for (let i = 0; i < newLen; i++) {
        const row = m(items[i]);
        arr[i] = row;
        if (frag) frag.appendChild(row.n);
      }
    } catch (error) {
      arr.length = 0;
      throw error;
    }
    container.insertBefore(frag ?? (arr[0] as AotLeafRow).n, rep.a ? rep.a.nextSibling : null);
    return;
  }
  const reuse = Math.min(oldLen, newLen);
  let firstDirty = reuse, lastDirty = -1;
  if (rep.f === 0) {
    const p = rep.b.p;
    for (let i = 0; i < reuse; i++) {
      const row = arr[i] as AotLeafRow;
      if (full || !Object.is(row.v, items[i])) p(row, items[i]);
    }
  } else {
    for (let i = 0; i < reuse; i++) {
      if (rebindEntry(rep, arr[i], items[i], full)) {
        if (i < firstDirty) firstDirty = i;
        lastDirty = i;
      }
    }
  }
  if (newLen > reuse) {
    const addCount = newLen - reuse;
    if (rep.f === 0) {
      const m = rep.b.m;
      const frag = addCount > 1 ? container.ownerDocument!.createDocumentFragment() : null;
      const tail = lastRepeatNode(rep, reuse);
      const ref = tail ? tail.nextSibling : container.firstChild;
      arr.length = newLen;
      try {
        for (let i = 0; i < addCount; i++) {
          const row = m(items[reuse + i]);
          arr[reuse + i] = row;
          if (frag) frag.appendChild(row.n);
        }
      } catch (error) {
        arr.length = reuse;
        throw error;
      }
      container.insertBefore(frag ?? (arr[reuse] as AotLeafRow).n, ref);
      return;
    }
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
  const isLeaf = rep.f === 0;
  while (start < oldLen && start < newLen && oldKeys[start] === nextKeys[start]) {
    const e = arr[start], it = items[start++];
    if (isLeaf) { if (full || !Object.is((e as AotLeafRow).v, it)) rep.b.p(e as AotLeafRow, it); }
    else if (rebindEntry(rep, e, it, full)) anyDirty = true;
  }
  let oldEnd = oldLen, newEnd = newLen;
  while (oldEnd > start && newEnd > start && oldKeys[oldEnd - 1] === nextKeys[newEnd - 1]) {
    const e = arr[--oldEnd], it = items[--newEnd];
    if (isLeaf) { if (full || !Object.is((e as AotLeafRow).v, it)) rep.b.p(e as AotLeafRow, it); }
    else if (rebindEntry(rep, e, it, full)) anyDirty = true;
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
        else for (let i = start; i < oldEnd; i++) rmLeaf((arr[i] as AotLeafRow).n);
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
  if (rep.vp && aotVirtualEngine) {
    aotVirtualEngine.sync(host, rep, items, full);
    return;
  }

  const keyFn = rep.k;
  if (rep.f === 0 && !full && keyFn && syncLeafFastKeyed(rep, items, container, keyFn)) return;
  const order = keyFn && items.length
    ? collectKeys(
      items,
      keyFn,
      rep.ks,
      rep.nk,
      rep.mp!,
      rep.f === 0 || rep.b.fs === 3 ? rep.rs : undefined,
      rep.f === 0,
    )
    : 0;
  if (order === 2 && rep.ks.length === rep.rs.length) return reconcileByKey(host, rep, items, container, full);
  if (keyFn && !order) {
    if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && items.length) warnInvalidKey(rep);
    clearKeys(rep);
  }
  syncPositional(host, rep, items, container, full);
  if (keyFn && order) rep.rs.length === items.length ? commitKeys(rep) : clearKeys(rep);
}

/** Reconcile a fast monomorphic leaf `<for>` repeat (`resolved === _U` forces teardown for fused `<if><for>`). */
export function _forF(host: AotHost, rep: AotLeafRepeat | undefined, resolved: unknown, full?: boolean): void {
  if (!rep) return;
  if (resolved === _U) {
    rep.y = true;
    rep.pr = undefined;
    syncRepeatCore(host, rep, EMPTY_ITEMS, full);
    return;
  }
  const partial = (rep.s || host.$pr) ? host.$i(rep.col, rep.s) : false;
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

const repeatQ: QueueState = [[], 0, 0, 0];
const allQs: readonly QueueState[] = [repeatQ, condQ, patchQ];

/**
 * Isolate a nested custom-element mount from any enclosing parent's active
 * structural queues so the child drains all of its own `<for>`/`<if>`/patch
 * work before `hydratedCallback()` and `$whenRendered()` observe completion.
 */
export function withIsolatedStructuralQueues<T>(fn: () => T): T;
export function withIsolatedStructuralQueues<T, A, B, C>(
  fn: (a: A, b: B, c: C) => T,
  a: A,
  b: B,
  c: C,
): T;
export function withIsolatedStructuralQueues(
  fn: (a?: never, b?: never, c?: never) => unknown,
  a?: never,
  b?: never,
  c?: never,
): unknown {
  if (!repeatQ[3] && !condQ[3] && !patchQ[3]) return fn(a, b, c);
  const saved = allQs.map((q) => {
    const prev: [number, number, number, number] = [q[1], q[2], q[3], q[0].length];
    q[1] = q[2] = q[0].length;
    q[3] = 0;
    return prev;
  });
  try {
    return fn(a, b, c);
  } finally {
    for (let i = 0; i < 3; i++) {
      const q = allQs[i], p = saved[i];
      q[1] = p[0]; q[2] = p[1]; q[3] = p[2]; q[0].length = p[3];
    }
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
  const q = repeatQ[0];
  if (repeatQ[3]) {
    q.push(host, rep, resolved, full);
    return;
  }
  repeatQ[3] = 1;
  try {
    for (;;) {
      runGeneralRepeat(host, rep, resolved, full);
      let c = repeatQ[2];
      if (c >= q.length) break;
      repeatQ[2] = c + 4;
      host = q[c++] as AotHost;
      rep = q[c++] as AotGeneralRepeat;
      resolved = q[c++];
      full = q[c] as boolean | undefined;
    }
  } finally {
    q.length = repeatQ[2] = repeatQ[1];
    repeatQ[3] = 0;
  }
}

const EMPTY_BOX: AotHtmlBox = { h: '' };

function resolveBox(h: string | 0 | AotHtmlBox): AotHtmlBox {
  return !h ? EMPTY_BOX : typeof h === 'string' ? { h } : h;
}

type RefWireFn = (
  h: AotHost,
  v: AotView,
  s: AotScope | undefined,
  rt: Node,
  e: readonly (Node | undefined)[] | null,
  spec: readonly unknown[],
  isRoot: number,
) => void;
type PrimeFn = (h: AotHost, v: AotView, s: AotScope | undefined, spec: readonly unknown[]) => void;

function wireBlock(
  h: AotHost,
  v: AotView,
  s: AotScope | undefined,
  rt: Node,
  e: readonly (Node | undefined)[] | null,
  w: AotBlockDef[7],
  f: number,
): void {
  if (!w) return;
  if (typeof w[0] === 'function') (w[0] as RefWireFn)(h, v, s, rt, e, w, f & 2);
  else _evs(h, v, s, rt, e, w);
}

function _stY(
  _h: AotHost,
  rt: Node,
  s: AotScope | undefined,
  rs?: Node,
  re?: Node | null,
): AotView {
  const v = _vw(rt as ParentNode & Node, s, void 0, 0, 0, 0, _noop);
  if (rs) v.n = _rn(rs, re ?? null, v);
  return v;
}

function _stM(
  this: AotBlockSpec,
  h: AotHost,
  s: AotScope | undefined,
  pr: AotView | undefined,
  ct: (ParentNode & Node) | null,
): AotView {
  const f = (this.d as number) | 0;
  const r = _clf(this.h, h.ownerDocument, ct, f & 1);
  const v = _vw(r, s, pr, 0, 0, 0, _noop);
  if (!(f & 2)) {
    v.n = _cn(r);
    if (ct) v.c = ct;
  }
  return v;
}

/** Shared zero-closure descriptor factory for 100%-static `<if>` / `<for>` / root blocks. */
export function _stb(h: string | 0 | AotHtmlBox, flags?: number): AotBlockSpec {
  const box = resolveBox(h);
  const d = flags ?? 0;
  return box.h
    ? { h: box, m: _stM, y: _stY, p: _noop, d }
    : { h: box, m: _stM, y: _stY, p: _noop, e: 1, d };
}

type VpHookFn = (
  target: AotView | AotRepeat,
  e: readonly (Node | undefined)[] | null,
  r: Node,
  spec: readonly unknown[],
  at?: number,
) => void;

const resolveLazy = <T>(x: T | (() => T)): T => (typeof x === 'function' ? (x as () => T)() : x);

function assignAttrEls(
  v: AotView,
  ae: readonly number[] | 0 | undefined,
  e: readonly (Node | undefined)[] | null,
  r: Node,
  tc: number,
): void {
  if (!ae) return;
  const base = tc - ae.length;
  for (let i = 0; i < ae.length; i++) {
    const idx = ae[i];
    if (idx) v.t[base + i] = e![idx];
    else if (r.nodeType === 1) v.t[base + i] = r;
  }
}

function _bm(
  this: AotBlockSpec,
  h: AotHost,
  s: AotScope | undefined,
  pr: AotView | undefined,
  ct: (ParentNode & Node) | null,
): AotView {
  const d = this.d as AotBlockDef;
  const f = d[0], tc = d[1], ms = d[3], ae = d[4], cd = d[6], w = d[7], rp = d[8], vp = d[10];
  const conds = resolveLazy(cd);
  const reps = resolveLazy(rp);
  const cLen = conds ? conds.length / 3 : 0;
  const rLen = reps ? reps.length >> 3 : 0;
  const doc = h.ownerDocument;
  const r = _clf(this.h, doc, ct, f & 1);
  const v = _vw(r, s, pr, tc, cLen, rLen, this.p);
  const e = f & 4 ? _els(r) : null;
  const ra = rLen ? new Array<Comment>(rLen) : undefined;
  if (ms) _ms(v, doc, e, r, ms, ra);
  if (reps) {
    for (let i = 0, ri = 0; i < reps.length; i += 8, ri++) {
      const before = reps[i + 5] as number;
      const a = before < 0 ? null : ra![ri];
      if (before >= 0 && !a) continue;
      const pIdx = reps[i + 4] as number;
      const c = (pIdx ? e![pIdx] : r) as (ParentNode & Node) | undefined;
      if (!c) continue;
      v.rp[ri] = reps[i] === 1
        ? _rg(
          reps[i + 1] as AotBlockSpec,
          reps[i + 2] as string,
          reps[i + 3] as AotKeyFn,
          c,
          a,
          s,
          v,
          reps[i + 6] as PathSpec,
        )
        : _rf(
          reps[i + 1] as AotLeafSpec,
          reps[i + 3] as AotKeyFn,
          c,
          a,
          reps[i + 6] as PathSpec,
          s,
        );
    }
    if (vp) (vp[0] as VpHookFn)(v, e, r, vp);
  }
  assignAttrEls(v, ae, e, r, tc);
  try {
    wireBlock(h, v, s, r, e, w, f);
    if (!(f & 2)) {
      v.n = _cn(r);
      if (!h.$us || _sk(s)) this.p(h, v, s, void 0, false);
      if (cLen || rLen) { if (ct && ct !== r) _rc(v, r, ct); }
      else if (ct) v.c = ct;
    }
  } catch (err) {
    disposeView(h, v, false);
    throw err;
  }
  return v;
}

function _by(
  this: AotBlockSpec,
  h: AotHost,
  rt: Node,
  s: AotScope | undefined,
  rs?: Node,
  re: Node | null = null,
): AotView {
  const d = this.d as AotBlockDef;
  const f = d[0], tc = d[1], ly = d[2], ae = d[4], tx = d[5], cd = d[6], w = d[7], rp = d[8], pr = d[9], vp = d[10];
  const conds = resolveLazy(cd);
  const reps = resolveLazy(rp);
  const cLen = conds ? conds.length / 3 : 0;
  const rLen = reps ? reps.length >> 3 : 0;
  let fusedCount = 0;
  if (reps) for (let i = 0; i < reps.length; i += 8) if ((reps[i] as number) >= 2) fusedCount++;
  const totalConds = cLen + fusedCount;
  const plainRLen = rLen - fusedCount;
  const v = _vw(rt as ParentNode & Node, s, void 0, tc, cLen, rLen, this.p);
  try {
    if (ly) {
      const si = _ssi(ly, rt, (totalConds ? 1 : 0) | (plainRLen ? 2 : 0), rs ? rs.nextSibling : rt.firstChild, re);
      const e = si.e;
      const cm = totalConds && si.c.length === totalConds * 2 ? si.c : null;
      const rmk = plainRLen && si.r.length === plainRLen ? si.r : null;
      if (tx) {
        for (let i = 0, ti = 0; i < tx.length; i += 3, ti++) {
          const pIdx = tx[i];
          const p = pIdx ? e[pIdx] : rt;
          if (!p) continue;
          const succ = tx[i + 1];
          const mb = tx[i + 2];
          const mk = mb > 0
            ? (cm ? cm[(mb - 1) * 2] : null)
            : mb < 0
              ? (rmk ? rmk[-mb - 1].start : null)
              : null;
          v.t[ti] = pIdx ? _ft(p, succ, void 0, null, mk) : _ft(p, succ, rs, re, mk);
        }
      }
      assignAttrEls(v, ae, e, rt, tc);
      wireBlock(h, v, s, rt, e, w, f);
      if (conds || reps) {
        const st: Node[] = [];
        if (conds) {
          let condCm = cm;
          if (cm && fusedCount && reps) {
            condCm = [];
            for (let ci = 0; ci < totalConds; ci++) {
              let fused = false;
              for (let i = 0; i < reps.length; i += 8) if (reps[i] === ci + 2) { fused = true; break; }
              if (!fused) condCm.push(cm[ci * 2], cm[ci * 2 + 1]);
            }
          }
          _hcs(h, v, condCm, e, rt, s, rs, re, st, conds);
        }
        if (reps) {
          for (let i = 0, ri = 0, pri = 0, vpi = 1; i < reps.length; i += 8, ri++) {
            const kind = reps[i] as number;
            const col = reps[i + 6] as PathSpec;
            const rd = reps[i + 7] as 0 | ((h: AotHost, s?: AotScope) => unknown);
            let vpAt = 0;
            if (vp && vp[vpi] === ri) {
              vpAt = vpi;
              vpi += 4;
            }
            let mk: SSRRepeatRange | undefined;
            let val: unknown;
            let hasCol: boolean | undefined;
            if (kind >= 2) {
              const origCi = kind - 2;
              const cs = reps[i + 2] as string | ((h: AotHost, s?: AotScope) => number);
              const state = typeof cs === 'string'
                ? (h.$k(cs, s) ? (_t(_r(h, cs)) ? 1 : 0) : -1)
                : cs(h, s);
              mk = _ufc(cm?.[origCi * 2], cm?.[origCi * 2 + 1], st);
              val = state === 1 ? (rd ? rd(h, s) : _r(h, col as string)) : EMPTY_ITEMS;
              hasCol = state === 0 ? true : state === 1 ? h.$k(col, s) : false;
            } else {
              mk = rmk?.[pri++];
              val = rd ? rd(h, s) : _r(h, col as string);
            }
            const target = resolveHydrateRepeatTarget(
              h, mk, e, rt, rs, re, reps[i + 4] as number, reps[i + 5] as number, st,
            );
            if (target) {
              const rep = kind === 1
                ? _rg(reps[i + 1] as AotBlockSpec, reps[i + 2] as string, reps[i + 3] as AotKeyFn, target[0], target[1], s, v, col)
                : _rf(reps[i + 1] as AotLeafSpec, reps[i + 3] as AotKeyFn, target[0], target[1], col, s);
              if (vp && vpAt) (vp[0] as VpHookFn)(rep, e, rt, vp, vpAt);
              hydrateRepeatCommon(h, rep, mk, target[0], Array.isArray(val) ? val : EMPTY_ITEMS, hasCol ?? h.$k(col, s), st);
              v.rp[ri] = rep;
            }
          }
        }
        _rm(st);
      }
      if (pr && ((f & 8) || !h.$mp)) {
        (typeof pr === 'function' ? pr : (pr[0] as PrimeFn))(h, v, s, pr as readonly unknown[]);
      }
    } else {
      wireBlock(h, v, s, rt, null, w, f);
    }
    if (rs) v.n = _rn(rs, re, v);
  } catch (err) {
    disposeView(h, v, false);
    throw err;
  }
  return v;
}

/** Shared zero-closure descriptor factory for data-driven general blocks (zero per-block `_m`/`_y` functions). */
export function _db(
  h: string | 0 | AotHtmlBox,
  p: AotPatchFn | 0,
  d: AotBlockDef,
  extra?: number,
  lz?: readonly string[],
): AotBlockSpec {
  const box = resolveBox(h);
  const x = extra ?? 0;
  const spec: {
    h: AotHtmlBox;
    m: AotBlockSpec['m'] | 0;
    y: AotBlockSpec['y'];
    p: AotPatchFn;
    d: AotBlockDef;
    e?: 1;
    fs?: 3;
    lz?: readonly string[];
  } = { h: box, m: x & 4 ? 0 : _bm, y: _by, p: p || _noop, d };
  if (x & 1) spec.e = 1;
  if (x & 2) spec.fs = 3;
  if (lz) spec.lz = lz;
  return spec as AotBlockSpec;
}

/** Mutually exclusive `<if>` / `<else>` conditional pair — evaluates guard & condition once. */
export function _ce(
  h: AotHost,
  v: AotView,
  i: number,
  c: boolean,
  bT: AotBlockSpec | string,
  bF: AotBlockSpec | string,
  rk: boolean,
  fl?: boolean | number,
  kT?: string,
  kF?: string,
): void {
  _cond(h, v, i, c, bT, rk, fl, kT);
  _cond(h, v, i + 1, !c, bF, rk, fl, kF);
}

/** Batch patch simple single-property boolean `<if>` conditionals on a hoisted object (`raw = (slot << 2) | neg | (hasDk << 1)`). */
export function _pc(
  h: AotHost,
  v: AotView,
  o: Record<string, unknown> | undefined,
  u: 1 | 2,
  rk: boolean,
  fl: boolean | number | undefined,
  d: readonly (number | string | AotBlockSpec)[],
  dk?: string,
): void {
  const full = u > 1;
  if (!full && o == null) return;
  for (let i = 0, n = d.length; i < n; i += 3) {
    const prop = d[i + 1] as string;
    if (full || Object.hasOwn(o!, prop)) {
      const raw = d[i] as number;
      const tv = o != null && _t(o[prop]);
      _cond(h, v, raw >> 2, raw & 1 ? !tv : tv, d[i + 2] as AotBlockSpec | string, rk, fl, raw & 2 ? dk : void 0);
    }
  }
}

/**
 * Register the missing-virtualizer SSR fallback (1-arg legacy form) OR attach
 * `<for virtual>` plans for data-driven `_db` blocks (`d[10] = [_vp, repIdx, plan, sr, vsk, ...]`,
 * sorted ascending by `repIdx` so `_by` hydrates in O(1) per repeat with zero tuple allocations).
 */
export function _vp(plan: VirtualPlanV1): VirtualPlanV1;
export function _vp(
  target: AotView | AotRepeat,
  e: readonly (Node | undefined)[] | null,
  r: Node,
  spec: readonly unknown[],
  at?: number,
): void;
export function _vp(
  first: VirtualPlanV1 | AotView | AotRepeat,
  e?: readonly (Node | undefined)[] | null,
  r?: Node,
  spec?: readonly unknown[],
  at?: number,
): unknown {
  virtualFallbackHydrate = hydrateVirtualFallback;
  if (!spec) return first;
  const one = at !== void 0;
  for (let i = one ? at : 1, end = one ? at + 4 : spec.length; i < end; i += 4) {
    const rep = one ? (first as AotRepeat) : (first as AotView).rp[spec[i] as number];
    if (!rep) continue;
    rep.vp = spec[i + 1] as VirtualPlanV1;
    const sr = spec[i + 2] as number;
    if (sr >= 0) {
      const vs = (sr ? e?.[sr] : r) as Element | undefined;
      if (vs) rep.vs = vs;
    }
    const vsk = spec[i + 3] as ((h: AotHost, s: AotScope) => boolean) | 0;
    if (vsk) rep.vsk = vsk;
  }
  return void 0;
}

