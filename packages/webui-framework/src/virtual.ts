// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in unified virtualized `<for>` runtime for Build-time AOT Client JS
 * (`@microsoft/webui-framework/virtual.js`).
 *
 * Uses compact free functions and monomorphic records so minifiers mangle
 * every internal symbol and minimize parsed/compiled JS heap while supporting:
 * - Fixed 1D (`m === 0`), Measured 1D (`m === 1`, Fenwick + sparse + shared ResizeObserver),
 *   and 2D uniform CSS / ARIA grids (`m === 2`)
 * - Segmented physical scroll rail beyond `SAFE_NATIVE_EXTENT_PX` (8M px)
 * - Outer scroll roots (`#id`, ancestor ref, `window`) with IO/RO/MO origin refresh & footer anchoring
 * - Focus/composition/popover leases across scroll-away + focus recovery on deletion
 * - O(delta) cached `virtual-sticky` prefix lookup, non-pixel CSS unit probes (`rem`/etc.)
 * - Smooth `$scrollToIndex` / `$scrollToKey` settlement, cancellation, and SSR seed adoption
 */

import { dotWalk } from './element/path.js';
import type { SSRRepeatRange } from './element/markers.js';
import type {
  VirtualFocusRecoveredDetail,
  VirtualPlanV1,
  VirtualRangeDetail,
  VirtualScrollToOptions,
  VirtualSeedV1,
} from './template-types.js';
import {
  afterHydrateRoot,
  createEntry,
  disposeView,
  flushGeneralEntry,
  insertViewBefore,
  lastViewNode,
  rebindEntry,
  registerHydratedRange,
  removeEntry,
} from './element/diff.js';
import {
  _mv,
  _rs,
  containsAcrossShadow as hasDesc,
  deepActiveElement as activeEl,
  EMPTY,
  parentOf,
} from './element/dom.js';
import { resolveCspNonce } from './trusted-types-policy.js';
import { setAotVirtualEngine } from './virtual-contract.js';
import type {
  AotGeneralRepeat,
  AotHost,
  AotKey,
  AotLeafRow,
  AotRepeat,
  AotScope,
  AotView,
} from './element/aot-types.js';

export const SAFE_NATIVE_EXTENT_PX = 8_000_000;
const RAIL_LOW = 1_000_000;
const RAIL_HIGH = 7_000_000;
const RAIL_MID = 4_000_000;
const MAX_LEASES = 8;
const REST_OV = 2;
const MAX_VEL_OV = 16;
const MAX_OV = 64;

const FLAG_FLAT = 1;
const FLAG_ARIA_GRID = 8;
const MODE_MEASURED = 1;
const MODE_GRID = 2;
const ANCHOR_END = 1;
const CK_LIST = 1;
const CK_TBODY = 2;

export const VIRTUAL_BASE_CSS =
  '[data-wv-spacer]{display:block;block-size:0;margin:0;padding:0;border:0;' +
  'list-style:none;pointer-events:none;user-select:none;contain:strict}' +
  'tr[data-wv-spacer]{display:table-row;contain:none}' +
  'tr[data-wv-spacer]>td{padding:0;border:0}' +
  'tr[data-wv-spacer]>td:empty{line-height:0}' +
  '[data-wv-probe]{position:fixed;inset:0;visibility:hidden;pointer-events:none;border:0;padding:0;margin:0;contain:strict}' +
  '[data-wv-spacer^="grid-"]{grid-column:1 / -1}' +
  '[data-wv-sticky]{position:sticky;inset-block-start:0;z-index:1}' +
  '[data-wv-list]{overflow-anchor:none}' +
  'table[data-wv-table]{table-layout:fixed}';

export type { VirtualFocusRecoveredDetail, VirtualRangeDetail, VirtualScrollToOptions };

const { abs, ceil, floor, max, min, round } = Math;
const PASSIVE = { passive: true } as const;
const PASSIVE_CAP = { passive: true, capture: true } as const;
const ROOT_SCROLL_EVS = ['scroll', 'scrollend'] as const;
const ROOT_INPUT_EVS = ['wheel', 'keydown', 'pointerdown', 'touchstart'] as const;
const NOOP = (): void => {};
const EL_EVS = ['focusin', 'focusout', 'compositionstart', 'compositionend'] as const;
const ARIA_ATTRS = ['aria-setsize', 'aria-posinset', 'aria-colindex', 'aria-rowindex'] as const;
const POS_ROLES = new Set(['option', 'listitem', 'article']);
const C_PROPS = ['paddingInlineStart', 'paddingInlineEnd', 'display', 'gridTemplateColumns', 'gridTemplateRows'] as const;
const UNIT_PX: Record<string, number> = {
  rem: 16, em: 16, pc: 16, lh: 24, rlh: 24, pt: 1.33, in: 96, cm: 37.8, mm: 3.78, q: 0.945,
};

const styledRoots = new WeakSet<Node>();
const sharedSheets = new WeakMap<Document, CSSStyleSheet>();
const politeRegions = new WeakMap<Document, HTMLElement>();
const savedSeeds = new WeakMap<Element, VirtualSeedV1>();
const savedContainers = new WeakMap<HTMLElement, { s: string[]; ar?: boolean; ac?: boolean }>();
const authoredAriaCache = new WeakMap<object, number>();
const hostStates = new WeakMap<AotHost, Set<VState>>();
const pendingMounts = new WeakMap<AotRepeat, { h: AotHost; it: readonly unknown[]; fl: boolean }>();
const hookedProtos = new WeakSet<object>();
const docObservers = new WeakMap<Document, DocObs>();

const rAF: (fn: FrameRequestCallback) => number = globalThis.requestAnimationFrame
  ?? ((fn) => setTimeout(() => fn(Date.now()), 0) as unknown as number);
const cAF: (id: number) => void = globalThis.cancelAnimationFrame ?? clearTimeout;

// ── Cross-Shadow DOM, CSS, Spacer & ARIA Helpers ────────────────────

function findById(el: HTMLElement, id: string): HTMLElement | null {
  for (let c = parentOf(el); c; c = parentOf(c)) if (c.nodeType === 1 && (c as HTMLElement).id === id) return c as HTMLElement;
  return null;
}

function ensureCss(node: Node): void {
  const doc = node.ownerDocument;
  if (!doc) return;
  const root = node.getRootNode();
  const isDoc = root.nodeType === 9;
  if (!isDoc && !(root.nodeType === 11 && (root as ShadowRoot).host)) return;
  if (styledRoots.has(root)) return;
  styledRoots.add(root);
  const sel = 'style[data-webui-resource="webui-virtual-ssr"]';
  if ((root as ParentNode).querySelector(isDoc ? `style[data-webui-render-policy],${sel}` : sel)) return;
  if (!isDoc && 'adoptedStyleSheets' in root && typeof CSSStyleSheet === 'function') {
    try {
      let sh = sharedSheets.get(doc);
      if (!sh) { sh = new CSSStyleSheet(); sh.replaceSync(VIRTUAL_BASE_CSS); sharedSheets.set(doc, sh); }
      const sr = root as ShadowRoot;
      if (!sr.adoptedStyleSheets.includes(sh)) sr.adoptedStyleSheets = [...sr.adoptedStyleSheets, sh];
      return;
    } catch { /* fallback */ }
  }
  const t = isDoc ? (doc.head ?? doc.documentElement) : (root as ParentNode);
  if (!t) return;
  const st = doc.createElement('style');
  st.setAttribute('data-webui-resource', 'webui-virtual-ssr');
  st.setAttribute('data-webui-strategy', 'style');
  const nonce = resolveCspNonce(doc);
  if (nonce) st.setAttribute('nonce', nonce);
  st.textContent = VIRTUAL_BASE_CSS;
  t.appendChild(st);
}

function mkSpacer(doc: Document, p: VirtualPlanV1, tok: string): HTMLElement {
  const el = doc.createElement(p.ck === CK_LIST ? 'li' : p.ck === CK_TBODY ? 'tr' : 'div');
  el.setAttribute('aria-hidden', 'true');
  el.setAttribute('role', 'presentation');
  el.setAttribute('data-wv-spacer', tok);
  if (p.ck === CK_TBODY) {
    const td = doc.createElement('td');
    td.setAttribute('colspan', String(max(1, p.tc ?? 1)));
    el.appendChild(td);
  }
  return el;
}

function setSpacer(sp: Element, p: VirtualPlanV1, px: number): void {
  const t = (p.ck === CK_TBODY ? sp.firstElementChild : sp) as HTMLElement | null;
  if (!t) return;
  setCss(t, 'blockSize', `${px > 0 ? round(px * 100) / 100 : 0}px`);
  sp.removeAttribute('data-wv-s');
}

function setAttr(el: Element, k: string, v: string): void {
  if (el.getAttribute(k) !== v) el.setAttribute(k, v);
}

function setCss(
  el: HTMLElement,
  p: 'inlineSize' | 'blockSize' | 'paddingInlineStart' | 'paddingInlineEnd' | 'marginInlineStart' | 'display' | 'gridTemplateColumns' | 'gridTemplateRows' | 'gridRowStart' | 'gridColumnStart',
  v: string,
): void {
  if (el.style[p] !== v) el.style[p] = v;
}

function toInt(v: unknown, fb: number): number {
  const n = typeof v === 'number' || (typeof v === 'string' && v.trim()) ? Number(v) : -1;
  return Number.isFinite(n) && n >= 0 ? floor(n) : fb;
}

function readPath(h: AotHost, path: string, sc?: AotScope): unknown {
  const d = path.indexOf('.'), b = _rs(h, sc, d < 0 ? path : path.slice(0, d));
  return d < 0 ? b : dotWalk(b, path, d + 1);
}

function keyOf(rep: AotRepeat, item: unknown, fb: number): AotKey {
  if (rep.k) {
    try {
      const k = rep.k(item);
      if (typeof k === 'string' || Number.isFinite(k)) return k as AotKey;
    } catch { /* fallback */ }
  }
  return fb;
}

function rebind(s: VState, e: AotLeafRow | AotView, val: unknown, full?: boolean): void {
  if (rebindEntry(s.rep, e, val, full)) flushGeneralEntry(s.h, s.rep as AotGeneralRepeat, e as AotView);
}

function firstEl(rep: AotRepeat, e: AotLeafRow | AotView): Element | null {
  if (rep.f === 0) return (e as AotLeafRow).n;
  const v = e as AotView;
  let n: Node | null = v.n[0] ?? null;
  const end = lastViewNode(v);
  while (n && n.nodeType !== 1) n = n === end ? null : n.nextSibling;
  return n as Element | null;
}

function mvAfter(el: ParentNode & Node, node: Node, cur: Node | null): Node {
  _mv(el, node, cur ? cur.nextSibling : null);
  return node;
}

function moveAfter(h: AotHost, rep: AotRepeat, cur: Node | null, c: ParentNode & Node, e: AotLeafRow | AotView): Node | null {
  const ref = cur ? cur.nextSibling : c.firstChild;
  if (rep.f === 0) { const n = (e as AotLeafRow).n; _mv(c, n, ref); return n; }
  const v = e as AotView;
  insertViewBefore(h, ref, c, v);
  return lastViewNode(v) ?? cur;
}

function ariaMask(rep: AotRepeat, items: readonly unknown[]): number {
  const key = rep.b as object;
  const hit = authoredAriaCache.get(key);
  if (hit !== undefined) return hit;
  let m = 0;
  if (rep.f === 0) {
    try {
      const el = rep.b.m(items.length > 0 ? items[0] : {}).n;
      for (let i = 0; i < 4; i++) if (el.hasAttribute(ARIA_ATTRS[i])) m |= 1 << i;
      if (items.length > 0) authoredAriaCache.set(key, m);
      return m;
    } catch { return 0; }
  }
  const h = rep.b.h.h;
  if (h) {
    let i = h.indexOf('<');
    while (i >= 0 && (h[i + 1] === '!' || h[i + 1] === '?')) i = h.indexOf('<', h.indexOf('>', i) + 1);
    if (i >= 0) {
      let j = i + 1, q = 0;
      for (; j < h.length; j++) {
        const c = h.charCodeAt(j);
        if (q) { if (c === q) q = 0; } else if (c === 34 || c === 39) q = c; else if (c === 62) break;
      }
      const tag = h.slice(i, j).toLowerCase();
      for (let k = 0; k < 4; k++) {
        const a = ARIA_ATTRS[k];
        let p = tag.indexOf(a);
        while (p > 0) {
          const b = tag.charCodeAt(p - 1), nx = tag.charCodeAt(p + a.length);
          if ((b <= 32 || b === 47) && (nx !== nx || nx <= 32 || nx === 61 || nx === 47)) { m |= 1 << k; break; }
          p = tag.indexOf(a, p + 1);
        }
      }
    }
  }
  authoredAriaCache.set(key, m);
  return m;
}

function setRowAria(el: Element | null, g: number, tot: number, isList: boolean, am: number, th: number): void {
  if (!el || tot <= 0) return;
  const role = el.getAttribute('role');
  if (role === 'treeitem') return;
  if (th >= 0 || el.localName === 'tr' || role === 'row') {
    if ((am & 8) === 0) setAttr(el, ARIA_ATTRS[3], String(max(0, th) + g + 1));
    return;
  }
  if ((am & 3) === 3 || (!isList && (!role || !POS_ROLES.has(role)))) return;
  if ((am & 1) === 0) setAttr(el, ARIA_ATTRS[0], String(tot));
  if ((am & 2) === 0) setAttr(el, ARIA_ATTRS[1], String(g + 1));
}

const getSeeds = (): VirtualSeedV1[] | undefined =>
  typeof window < 'u' ? (window.__webui as { virtualSeeds?: VirtualSeedV1[] } | undefined)?.virtualSeeds : undefined;

function parseSeed(el: Element): VirtualSeedV1 | undefined {
  const raw = el.getAttribute('data-wv-seed');
  if (!raw) return;
  el.removeAttribute('data-wv-seed');
  const id = Number(raw), arr = Number.isFinite(id) ? getSeeds() : undefined;
  const i = Array.isArray(arr) ? arr.findIndex((s) => s?.id === id) : -1;
  if (i < 0) return;
  const s = arr!.splice(i, 1)[0];
  if (!arr!.length) delete (window.__webui as Record<string, unknown>).virtualSeeds;
  return s;
}

function snapSeeds(root: ParentNode | null | undefined, doc?: Document | null): void {
  const arr = getSeeds();
  if (!arr?.length) return;
  const st: ParentNode[] = [];
  if (doc && doc !== root) st.push(doc);
  if (root) st.push(root);
  while (st.length && arr.length) {
    for (const el of st.pop()!.querySelectorAll('*')) {
      const sd = savedSeeds.has(el) ? undefined : parseSeed(el);
      if (sd) savedSeeds.set(el, sd);
      if (el.shadowRoot) st.push(el.shadowRoot);
    }
  }
}

function consumeSeed(a: Comment | null, end: Comment | null): VirtualSeedV1 | undefined {
  for (let c = a?.nextSibling ?? null; c && c !== end; c = c.nextSibling) {
    if (c.nodeType !== 1) continue;
    const el = c as Element;
    const sd = savedSeeds.get(el) ?? parseSeed(el);
    if (sd) { savedSeeds.delete(el); return sd; }
  }
}

function announce(doc: Document, msg: string): void {
  if (!doc.body) return;
  let r = politeRegions.get(doc);
  if (!r?.isConnected) {
    r = doc.createElement('div');
    r.setAttribute('role', 'status');
    r.setAttribute('aria-live', 'polite');
    r.setAttribute('aria-atomic', 'true');
    r.style.cssText = 'position:fixed;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)';
    doc.body.appendChild(r);
    politeRegions.set(doc, r);
  }
  r.textContent = '';
  r.textContent = msg;
}

function focusRow(el: Element | null, fb: HTMLElement): void {
  const ok = (x: HTMLElement): boolean => x.hasAttribute('tabindex') || x.tabIndex >= 0;
  let t = el as HTMLElement | null;
  if (t && !ok(t)) {
    t = t.querySelector<HTMLElement>('a[href],:is(button,input,select,textarea):not([disabled]),[tabindex]:not([tabindex="-1"])') ?? t;
  }
  t ??= fb;
  if (!ok(t)) t.setAttribute('tabindex', '-1');
  t.focus({ preventScroll: true });
}

function hasPop(el: Element): boolean {
  const pop = (x: Element): boolean => { try { return x.matches(':popover-open'); } catch { return false; } };
  const st: Element[] = [el];
  while (st.length) {
    const cur = st.pop()!;
    if (pop(cur) || (cur.localName === 'dialog' && (cur as HTMLDialogElement).open)) return true;
    const id = cur.getAttribute('popovertarget');
    if (id) { const p = (cur.getRootNode() as Document).getElementById?.(id); if (p && pop(p)) return true; }
    for (let c = cur.shadowRoot?.firstElementChild; c; c = c.nextElementSibling) st.push(c);
    for (let c = cur.firstElementChild; c; c = c.nextElementSibling) st.push(c);
  }
  return false;
}
// ── Segmented Rail (> 8M px) ────────────────────────────────────────

interface Rail { o: number; lp: number; ik: 0 | 1; td: boolean; rb: boolean; }

function clampOrig(o: number, tot: number): number {
  const m = max(0, tot - SAFE_NATIVE_EXTENT_PX);
  return o <= 0 ? 0 : o >= m ? m : o;
}

function railBegin(rl: Rail, phys: number, vh: number, tot: number): number {
  const h = max(1, vh);
  rl.rb = false;
  if (tot <= SAFE_NATIVE_EXTENT_PX) { rl.o = 0; return (rl.lp = max(0, phys)); }
  const maxL = max(0, tot - h), maxP = max(1, SAFE_NATIVE_EXTENT_PX - h);
  const cp = max(0, min(maxP, phys));
  if (rl.td) {
    const l = max(0, min(maxL, (cp / maxP) * maxL));
    rl.o = clampOrig(l - cp, tot); rl.lp = cp; rl.ik = 1;
    return l;
  }
  let l: number, np = cp;
  if (abs(cp - rl.lp) > h * 2 && rl.ik !== 0) {
    l = max(0, min(maxL, (cp / maxP) * maxL));
    rl.o = clampOrig(l - RAIL_MID, tot);
    np = max(0, min(maxP, l - rl.o));
    rl.rb = abs(np - cp) > 0.5;
  } else {
    l = max(0, min(maxL, rl.o + cp));
    if ((cp < RAIL_LOW && rl.o > 0) || (cp > RAIL_HIGH && rl.o + SAFE_NATIVE_EXTENT_PX < tot)) {
      const no = clampOrig(l - RAIL_MID, tot);
      if (no !== rl.o) { rl.o = no; np = max(0, min(maxP, l - no)); rl.rb = true; }
    }
  }
  rl.lp = np; rl.ik = 1;
  return l;
}

function railJump(rl: Rail, target: number, vh: number, tot: number): number {
  const h = max(1, vh);
  const cl = max(0, min(max(0, tot - h), target));
  if (tot <= SAFE_NATIVE_EXTENT_PX) { rl.o = 0; rl.rb = false; return (rl.lp = cl); }
  const no = clampOrig(cl - RAIL_MID, tot);
  rl.rb = no !== rl.o;
  rl.o = no;
  return (rl.lp = max(0, min(max(1, SAFE_NATIVE_EXTENT_PX - h), cl - no)));
}

function railOff(rl: Rail, px: number): number {
  return max(0, min(SAFE_NATIVE_EXTENT_PX, px - rl.o));
}

// ── Measured 1D (Fenwick + Sparse + Shared ResizeObserver) ──────────

interface ObsInfo { m: Measured; i: number; cb: (d: number) => void; ai: () => number; }
interface DocObs { ro: ResizeObserver; e: WeakMap<Element, ObsInfo>; }
interface Measured {
  sp: boolean; est: number;
  b: Float64Array | null; n: number; hi: number;
  ix: number[]; dl: number[]; sd: number;
  doc: Document | null; obs: Set<Element>; um: boolean;
}

function getDocObs(doc: Document): DocObs | null {
  if (typeof ResizeObserver !== 'function') return null;
  let sh = docObservers.get(doc);
  if (!sh) {
    const e = new WeakMap<Element, ObsInfo>();
    const pend = new Map<Measured, { d: number; cb: (d: number) => void }>();
    const ro = new ResizeObserver((list) => {
      for (let i = 0; i < list.length; i++) {
        const en = list[i], info = e.get(en.target);
        if (!info || !en.target.isConnected) continue;
        info.m.um = false;
        const bbs = en.borderBoxSize;
        const h = bbs?.length ? bbs[0].blockSize : (en.contentRect ? en.contentRect.height : -1);
        if (h < 0 || !Number.isFinite(h)) continue;
        if (h === 0) { const p = en.target.parentElement; if (p && !p.clientWidth && !p.clientHeight) continue; }
        const diff = mSet(info.m, info.i, h);
        if (!diff) continue;
        const da = info.i < info.ai() ? diff : 0;
        const c = pend.get(info.m);
        if (c) c.d += da; else pend.set(info.m, { d: da, cb: info.cb });
      }
      if (pend.size) {
        const bs = [...pend.values()];
        pend.clear();
        for (let i = 0; i < bs.length; i++) bs[i].cb(bs[i].d);
      }
    });
    docObservers.set(doc, sh = { ro, e });
  }
  return sh;
}

function mkMeasured(est: number, sp: boolean): Measured {
  return { sp, est, b: sp ? null : new Float64Array(1), n: 0, hi: 0, ix: [], dl: [], sd: 0, doc: null, obs: new Set(), um: false };
}

function bitPt(b: Float64Array, n: number, i: number): number {
  if (i < 0 || i >= n) return 0;
  const p = i + 1; let s = b[p]; const stop = p - (p & -p);
  for (let z = p - 1; z !== stop; z -= z & -z) s -= b[z];
  return s;
}

function bitAdd(b: Float64Array, n: number, i: number, d: number): void {
  if (!d || i < 0 || i >= n) return;
  for (let j = i + 1; j <= n; j += j & -j) b[j] += d;
}

function bitPre(b: Float64Array, n: number, end: number): number {
  let i = end > n ? n : end, s = 0;
  while (i > 0) { s += b[i]; i -= i & -i; }
  return s;
}

function spLb(ix: number[], t: number): number {
  let lo = 0, hi = ix.length;
  while (lo < hi) { const m = (lo + hi) >>> 1; if (ix[m] < t) lo = m + 1; else hi = m; }
  return lo;
}

function mReset(m: Measured, tot: number, sp: boolean, est: number, prev?: readonly unknown[], next?: readonly unknown[], rep?: AotRepeat): void {
  m.sp = sp; m.est = est;
  const nn = max(0, tot);
  if (!prev) mUnobs(m);
  if (sp) { m.b = null; m.n = nn; m.hi = 0; m.ix.length = m.dl.length = 0; m.sd = 0; return; }
  const pb = m.b, pn = m.n;
  const nb = new Float64Array(nn + 1);
  let p = 1; while ((p << 1) <= nn && (p << 1) > 0) p <<= 1;
  m.b = nb; m.n = nn; m.hi = nn ? p : 0; m.ix.length = m.dl.length = 0; m.sd = 0;
  if (pb && pn > 0 && nn > 0 && prev && next && rep) {
    const pl = min(pn, prev.length), nl = min(nn, next.length), ml = min(pl, nl);
    let pf = 0; while (pf < ml && prev[pf] === next[pf]) pf++;
    if (pf === ml) {
      for (let i = 0; i < pf; i++) { const d = bitPt(pb, pn, i); if (d) bitAdd(nb, nn, i, d); }
    } else {
      const sh = nl - pl; let sm = sh > 0;
      if (sm) for (let i = 0; i < pl; i++) if (prev[i] !== next[i + sh]) { sm = false; break; }
      if (sm) {
        for (let i = 0; i < pl; i++) { const d = bitPt(pb, pn, i); if (d) bitAdd(nb, nn, i + sh, d); }
      } else {
        const map = new Map<AotKey, number>();
        for (let i = 0; i < pl; i++) { const d = bitPt(pb, pn, i); if (d) map.set(keyOf(rep, prev[i], i), d); }
        if (map.size) for (let i = 0; i < nl; i++) { const d = map.get(keyOf(rep, next[i], i)); if (d !== undefined) bitAdd(nb, nn, i, d); }
      }
    }
  }
}

function mSet(m: Measured, i: number, h: number): number {
  if (i < 0 || i >= m.n || !Number.isFinite(h) || h < 0) return 0;
  if (m.b) {
    const diff = (h - m.est) - bitPt(m.b, m.n, i);
    if (abs(diff) < 0.01) return 0;
    bitAdd(m.b, m.n, i, diff);
    return diff;
  }
  const nd = h - m.est, pos = spLb(m.ix, i);
  if (pos < m.ix.length && m.ix[pos] === i) {
    const diff = nd - m.dl[pos];
    if (abs(diff) < 0.01) return 0;
    m.dl[pos] = nd; m.sd += diff; return diff;
  }
  if (abs(nd) < 0.01) return 0;
  m.ix.splice(pos, 0, i); m.dl.splice(pos, 0, nd); m.sd += nd; return nd;
}

function mOff(m: Measured, i: number): number {
  if (i <= 0) return 0;
  const c = i > m.n ? m.n : i;
  if (m.b) return c * m.est + bitPre(m.b, m.n, c);
  let d = 0;
  for (let k = 0; k < m.ix.length && m.ix[k] < c; k++) d += m.dl[k];
  return c * m.est + d;
}

function mSz(m: Measured, i: number): number {
  if (i < 0 || i >= m.n) return m.est;
  if (m.b) { const s = m.est + bitPt(m.b, m.n, i); return s > 0 ? s : 0; }
  const p = spLb(m.ix, i);
  if (p < m.ix.length && m.ix[p] === i) { const s = m.est + m.dl[p]; return s > 0 ? s : 0; }
  return m.est;
}

function mTot(m: Measured): number {
  return m.b ? m.n * m.est + bitPre(m.b, m.n, m.n) : m.n * m.est + m.sd;
}

function mIdx(m: Measured, y: number): number {
  if (!m.n || y <= 0) return 0;
  const est = m.est;
  if (m.b) {
    let idx = 0, acc = 0;
    for (let st = m.hi; st > 0; st >>= 1) {
      const nx = idx + st;
      if (nx <= m.n && nx * est + acc + m.b[nx] <= y) { idx = nx; acc += m.b[nx]; }
    }
    return idx >= m.n ? m.n - 1 : idx;
  }
  let cd = 0, prev = 0;
  for (let i = 0; i < m.ix.length; i++) {
    const di = m.ix[i], ob = di * est + cd;
    if (y < ob) return min(m.n - 1, max(prev, prev + floor((y - (prev * est + cd)) / est)));
    if (y < ob + max(0, est + m.dl[i])) return di;
    cd += m.dl[i]; prev = di + 1;
  }
  return min(m.n - 1, prev + floor(max(0, y - (prev * est + cd)) / est));
}

function mPrune(m: Measured, keep: { has(i: number): boolean }, ai: number): number {
  if (!m.sp) return 0;
  let w = 0, sum = 0, da = 0;
  for (let i = 0; i < m.ix.length; i++) {
    const idx = m.ix[i], d = m.dl[i];
    if (idx < m.n && keep.has(idx)) { m.ix[w] = idx; m.dl[w++] = d; sum += d; }
    else if (idx < ai) da -= d;
  }
  m.ix.length = m.dl.length = w; m.sd = sum;
  return da;
}

function mObs(m: Measured, doc: Document, rows: Iterable<Row>, cb: (d: number) => void, ai: () => number): void {
  const sh = getDocObs(doc);
  if (!sh) return;
  m.doc = doc;
  const nx = new Set<Element>();
  for (const r of rows) {
    if (!r.n) continue;
    nx.add(r.n);
    const prev = sh.e.get(r.n);
    sh.e.set(r.n, { m, i: r.i, cb, ai });
    if (!prev) { sh.ro.observe(r.n, { box: 'border-box' }); m.um = true; }
    else if (prev.i !== r.i || prev.m !== m) { sh.ro.unobserve(r.n); sh.ro.observe(r.n, { box: 'border-box' }); m.um = true; }
  }
  for (const old of m.obs) if (!nx.has(old) && sh.e.delete(old)) sh.ro.unobserve(old);
  m.obs = nx;
  if (!nx.size) m.um = false;
}

function mUnobs(m: Measured): void {
  const sh = m.doc ? docObservers.get(m.doc) : undefined;
  if (sh) for (const el of m.obs) if (sh.e.delete(el)) sh.ro.unobserve(el);
  m.obs.clear();
  m.um = false;
}

// ── State Records & Helpers ─────────────────────────────────────────

interface Row { i: number; k: AotKey; e: AotLeafRow | AotView; n: Element | null; }
interface Lease { i: number; f: boolean; c: boolean; p: boolean; }
interface GridWin { r0: number; r1: number; c0: number; c1: number; tr: number; tc: number; is: number; ie: number; }

interface VState extends EventListenerObject {
  h: AotHost; d: Document; rep: AotRepeat; p: VirtualPlanV1;
  el: HTMLElement; an: HTMLElement | null; sr?: HTMLElement | Window | null;
  sp: boolean; gr: boolean; am: number; ac: number;
  tb?: HTMLTableElement | null; th: number;
  rs: number; cs: number; vh: number; vw: number; rh: number; cw: number;
  rt: boolean; vi: boolean; pd?: boolean; pr?: HTMLElement | null;
  ss: Element; es: Element; gs: Element[];
  rm: Map<number, Row>; gw: Map<number, HTMLElement>; le: Map<AotKey, Lease>;
  st?: Row | null; me?: Measured | null; rl: Rail;
  ws: number; we: number; lw?: GridWin | null;
  tt: number; ds: number; it: readonly unknown[];
  ak?: AotKey; ai: number; ao: number; pi: boolean; pg?: boolean; pf: number;
  cl: number; cf: number; cx: FrameRequestCallback;
  oy: number; ox: number; lt: number; lx: number; ts: number; vl: number;
  lk: string; rf: number; su?: boolean; di?: boolean;
  so?: ResizeObserver | null; io?: IntersectionObserver | null; mo?: MutationObserver | null;
  sw?: { i: number; r: (ok: boolean) => void } | null;
  rw?: (() => void) | null;
  sc?: ((ok: boolean) => void) | null; sa?: boolean;
  sj: number; sv: number; pv: number; sb: number; si: number;
}
// ── Viewport, Origin, Scroll & 2D Grid ──────────────────────────────

function isWin(r: HTMLElement | Window): r is Window { return typeof (r as Window).scrollY === 'number'; }

function estUnit(val: number, unit: string | undefined, vh: number, vw: number): number {
  if (!unit) return val;
  if (UNIT_PX[unit]) return val * UNIT_PX[unit];
  const b = unit === 'vmin' ? min(vh, vw) : unit === 'vmax' ? max(vh, vw)
    : unit.endsWith('vh') || unit === 'vb' ? vh : unit.endsWith('vw') || unit === 'vi' ? vw : 1000;
  return (val * b) / 100;
}

function initPitch(s: VState): void {
  s.rs = max(1, estUnit(s.p.rs, s.p.ru, s.vh, s.vw));
  s.cs = max(1, estUnit(s.p.cs ?? s.p.rs, s.p.cu ?? s.p.ru, s.vh, s.vw));
}

function sPos(r: HTMLElement | Window, x?: boolean): number {
  return isWin(r) ? (x ? r.scrollX : r.scrollY) : (x ? r.scrollLeft : r.scrollTop);
}
function relTop(s: VState): number { return s.sr ? max(0, sPos(s.sr) - s.oy) : 0; }
function relLeft(s: VState): number {
  if (!s.sr) return 0;
  const raw = sPos(s.sr, true);
  return s.rt ? min(0, raw + s.ox) : max(0, raw - s.ox);
}

function refreshVp(s: VState): void {
  const de = s.d.documentElement, win = s.d.defaultView, r = s.sr;
  s.rt = win?.getComputedStyle?.(s.el).direction === 'rtl';
  const wh = win?.innerHeight || de.clientHeight || 600, ww = win?.innerWidth || de.clientWidth || 800;
  if (!r || isWin(r)) { s.rh = 0; s.vh = wh; s.vw = ww; return; }
  const ch = r.clientHeight, cw = r.clientWidth;
  s.rh = ch;
  s.vh = !ch || (ch > wh && r.scrollHeight <= ch + 2) ? wh : ch;
  s.vw = !cw || (cw > ww && r.scrollWidth <= cw + 2) ? ww : cw;
}

function refreshOrig(s: VState, entry?: IntersectionObserverEntry): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  let top = 0, left = 0, right = s.vw;
  if (!isWin(r)) {
    const rr = entry ? entry.rootBounds : r.getBoundingClientRect();
    if (!rr) return;
    top = rr.top + (entry ? max(0, rr.height - (s.rh || s.vh)) / 2 : r.clientTop);
    left = rr.left + (entry ? 0 : r.clientLeft);
    right = entry ? rr.right : left + r.clientWidth;
  }
  const cr = entry ? entry.boundingClientRect : s.el.getBoundingClientRect();
  const sx = sPos(r, true);
  s.oy = max(0, cr.top - top + sPos(r));
  s.ox = s.rt ? max(0, right - cr.right - sx) : max(0, cr.left - left + sx);
}

function tCols(s: VState): number {
  const cp = s.p.cp;
  return typeof cp === 'number' && cp > 0 ? cp : typeof cp === 'string' ? max(1, toInt(readPath(s.h, cp, s.rep.s), 1)) : 1;
}
function offOf(s: VState, i: number): number { return s.me ? mOff(s.me, i) : i * s.rs; }
function szOf(s: VState, i: number): number { return s.me ? mSz(s.me, i) : s.rs; }
function totPx(s: VState): number { return s.gr ? ceil(s.tt / tCols(s)) * s.rs : (s.me ? mTot(s.me) : s.tt * s.rs); }
function idxAt(s: VState, y: number): number { return s.tt <= 0 ? 0 : s.me ? mIdx(s.me, y) : min(s.tt - 1, floor(max(0, y) / s.rs)); }
function actRail(s: VState, tot = totPx(s)): Rail | null { return tot > SAFE_NATIVE_EXTENT_PX ? s.rl : null; }
function logTopOf(s: VState, phys = relTop(s)): number { const rl = actRail(s); return rl ? rl.o + phys : phys; }
function maxP(s: VState, tot = totPx(s)): number { return max(0, min(tot, SAFE_NATIVE_EXTENT_PX) - s.vh); }

function domMax(s: VState): number {
  const r = s.sr;
  if (!r) return 0;
  const de = isWin(r) ? s.d.documentElement : null;
  return max(0, (de ? de.scrollHeight : (r as HTMLElement).scrollHeight) - (de ? (de.clientHeight || s.vh) : (s.rh || s.vh)) - s.oy);
}

function clrPg(s: VState): void {
  if (s.pf) { cAF(s.pf); s.pf = 0; }
  s.pg = false;
}

function clrCl(s: VState): void {
  if (s.cf) { cAF(s.cf); s.cf = 0; }
  s.cl = 0;
}

function writeTop(s: VState, val: number, beh: ScrollBehavior = 'instant', left?: number): boolean {
  const r = s.sr;
  if (!r) return false;
  const top = max(0, s.oy + val);
  const lx = left !== undefined ? (s.rt ? -1 : 1) * max(0, s.ox + left) : undefined;
  const canTo = typeof r.scrollTo === 'function';
  const smooth = (beh === 'smooth' && canTo)
    || (beh === 'auto' && s.d.defaultView?.getComputedStyle?.(isWin(r) ? s.d.documentElement : r)?.scrollBehavior === 'smooth');
  if (!smooth) {
    clrPg(s);
    s.pg = true; s.lt = val;
    if (left !== undefined) s.lx = s.rt ? -left : left;
    s.pf = rAF(() => { s.pf = 0; s.pg = false; });
  }
  if (canTo) r.scrollTo(lx !== undefined ? { top, left: lx, behavior: beh } : { top, behavior: beh });
  else if (!isWin(r)) { r.scrollTop = top; if (lx !== undefined) r.scrollLeft = lx; }
  return smooth;
}

function shiftScroll(s: VState, d: number, rec?: boolean): void {
  if (!d) return;
  const c = relTop(s), ref = max(s.lt, s.cl);
  let base = c, dm = -1;
  // When rows shrink near the end, the browser has already clamped scrollTop
  // to domMax; apply d against pre-clamp s.lt/s.cl so we do not double-subtract.
  if (!rec && d < 0 && c < ref) {
    dm = domMax(s);
    if (c >= dm - 1.5) base = ref;
  }
  let t = base > 0 || s.p.an === ANCHOR_END ? max(0, base + d) : base;
  if (rec) { reconcileVp(s, true, true, t); t = s.lt; }
  if (dm >= 0 && t >= dm - 0.5) return;
  if (t !== c) writeTop(s, t);
}

function toBottom(s: VState): void {
  const tot = totPx(s), maxL = max(0, tot - s.vh), rl = actRail(s, tot);
  writeTop(s, rl ? railJump(rl, maxL, s.vh, tot) : maxP(s, tot));
}

function waitSmooth(s: VState, r: HTMLElement | Window, top: number, left?: number): Promise<boolean> {
  const d = isWin(r) ? s.d.documentElement : r;
  const gap = (c: number, dst: number, lim: number): number => abs(c - min(dst, max(0, lim)));
  const near = (t: number): boolean =>
    gap(sPos(r), top, (d?.scrollHeight ?? 0) - s.vh) <= t
    && (left === undefined || gap(abs(sPos(r, true)), left, (d?.scrollWidth ?? 0) - s.vw) <= t);
  if (near(1.5)) return Promise.resolve(true);
  return new Promise<boolean>((resolve) => {
    let raf = 0, ly = sPos(r), lx = abs(sPos(r, true)), idle = 0;
    const fin = (ok: boolean): void => {
      if (s.sc !== fin) return;
      s.sc = null; cAF(raf); resolve(ok && near(4));
    };
    const tick = (): void => {
      raf = 0;
      if (s.sc !== fin) return;
      const y = sPos(r), x = abs(sPos(r, true));
      if (abs(y - ly) < 0.5 && abs(x - lx) < 0.5) idle++; else { idle = 0; ly = y; lx = x; }
      if ((near(1.5) && idle >= 2) || idle >= 30) fin(true); else raf = rAF(tick);
    };
    s.sc = fin;
    raf = rAF(tick);
  });
}

function cancelJump(s: VState): void {
  s.sj++;
  s.sa = false;
  s.sc?.(false);
  if (s.sw) { const w = s.sw; s.sw = null; w.r(false); }
  if (s.rw) { const w = s.rw; s.rw = null; w(); }
}

function isOwnTop(s: VState, cur: number): boolean {
  return abs(cur - s.lt) <= 1.5 || (cur < s.lt && cur >= domMax(s) - 1.5);
}

function snapBox(el: HTMLElement): { s: string[]; ar?: boolean; ac?: boolean } {
  let sn = savedContainers.get(el);
  if (!sn) savedContainers.set(el, sn = { s: C_PROPS.map((p) => el.style[p]) });
  return sn;
}

function gridWin(s: VState, tc: number, st: number, sl: number, ob: number, oa: number): GridWin {
  const sc = max(1, tc), tr = ceil(s.tt / sc);
  const r0 = tr > 0 ? max(0, floor(st / s.rs) - ob) : 0;
  const r1 = tr > 0 ? min(tr, ceil((st + s.vh) / s.rs) + oa) : 0;
  const raw = s.rt ? abs(sl) : max(0, sl);
  const inl = s.p.sr === 0 ? min(raw, max(0, sc * s.cs - s.vw)) : raw;
  const co = s.p.ov !== undefined ? min(8, s.p.ov) : REST_OV;
  const c0 = max(0, floor(inl / s.cs) - co), c1 = min(sc, ceil((inl + s.vw) / s.cs) + co);
  return { r0, r1, c0, c1, tr, tc: sc, is: c0 * s.cs, ie: max(0, (sc - c1) * s.cs) };
}

function applyGridBox(s: VState, w: GridWin, lead: boolean, trail: boolean): void {
  const el = s.el, sn = snapBox(el), self = s.p.sr === 0, cols = max(1, w.c1 - w.c0), sp = s.ss as HTMLElement;
  if (self) { setCss(el, 'paddingInlineStart', ''); setCss(el, 'paddingInlineEnd', ''); setCss(sp, 'inlineSize', `${w.tc * s.cs}px`); }
  else { setCss(el, 'paddingInlineStart', `${w.is}px`); setCss(el, 'paddingInlineEnd', `${w.ie}px`); setCss(sp, 'inlineSize', `${max(0, w.tc * s.cs - w.is)}px`); }
  if (s.p.fl & FLAG_ARIA_GRID) {
    if ((s.ac & 1) === 0) { sn.ar = true; setAttr(el, 'aria-rowcount', String(w.tr)); }
    if ((s.ac & 2) === 0) { sn.ac = true; setAttr(el, 'aria-colcount', String(w.tc)); }
  } else {
    setCss(el, 'display', 'grid');
    let tpl = `repeat(${cols}, ${s.cs}px)`;
    if (self && (w.is > 0 || lead)) tpl = `${w.is}px ${tpl}`;
    if (self && (w.ie > 0 || trail)) tpl = `${tpl} ${w.ie}px`;
    setCss(el, 'gridTemplateColumns', tpl);
  }
}

function styleAriaRow(el: HTMLElement, r: number, c0: number, c1: number, cs: number, rs: number, self: boolean, isPx: number, off: readonly number[]): number {
  setAttr(el, 'aria-rowindex', String(r + 1));
  setCss(el, 'display', 'grid');
  setCss(el, 'blockSize', `${rs}px`);
  let mn = c0, mx = c1 - 1;
  for (let i = 0; i < off.length; i++) { if (off[i] < mn) mn = off[i]; if (off[i] > mx) mx = off[i]; }
  const span = max(1, mx - mn + 1);
  setCss(el, 'gridTemplateColumns', `repeat(${span}, ${cs}px)`);
  setCss(el, 'inlineSize', `${span * cs}px`);
  setCss(el, 'marginInlineStart', `${off.length ? (self ? mn * cs : (mn - c0) * cs) : (self ? isPx : 0)}px`);
  return mn;
}

function reconcileGrid(s: VState, tc: number, w: GridWin, dc: boolean, full?: boolean): [number, number] {
  const { h, rep, p, rs, cs, el, ss, es, gs, it, ds, tt, rm, gw, le } = s;
  const sp = s.sp, isAria = (p.fl & FLAG_ARIA_GRID) !== 0, self = p.sr === 0;
  let byK: Map<AotKey, Row> | null = null;
  if (dc && rm.size) { byK = new Map(); for (const r of rm.values()) byK.set(r.k, r); rm.clear(); }

  const want = new Set<number>();
  for (let r = w.r0; r < w.r1; r++) {
    for (let c = w.c0; c < w.c1; c++) {
      const idx = r * tc + c; if (idx >= tt) break;
      const l = sp ? idx - ds : idx;
      if (l >= 0 && l < it.length) want.add(idx);
    }
  }
  if (!byK) for (const [idx, r] of rm) if (!want.has(idx) && !le.has(r.k)) { removeEntry(h, rep, r.e); rm.delete(idx); }

  const ensure = (g: number, c: number, par: HTMLElement): Row | null => {
    const l = sp ? g - ds : g;
    if (l < 0 || l >= it.length) return null;
    const val = it[l], k = keyOf(rep, val, g);
    let r = byK ? byK.get(k) : rm.get(g);
    if (r) {
      if (byK) {
        byK.delete(k); r.i = g; r.k = k;
        rebind(s, r.e, val, full);
        r.n = firstEl(rep, r.e); rm.set(g, r);
      }
      if (isAria && r.n && (s.am & 4) === 0) setAttr(r.n, ARIA_ATTRS[2], String(c + 1));
      return r;
    }
    const e = createEntry(h, rep, val, par), n = firstEl(rep, e);
    if (isAria && n && (s.am & 4) === 0) setAttr(n, ARIA_ATTRS[2], String(c + 1));
    rm.set(g, r = { i: g, k, e, n });
    return r;
  };

  const lc = new Map<number, Row>();
  if (byK) {
    for (const [k, r] of byK) {
      if (!le.has(k)) continue;
      let ng = -1;
      for (let i = 0; i < it.length; i++) {
        const g = sp ? ds + i : i; if (g >= tt) break;
        if (keyOf(rep, it[i], g) === k) {
          ng = g;
          rebind(s, r.e, it[i], full);
          break;
        }
      }
      if (ng >= 0) { r.i = ng; if (!want.has(ng)) { byK.delete(k); rm.set(ng, r); lc.set(ng, r); } }
      else if (sp && r.i < tt) { byK.delete(k); rm.set(r.i, r); lc.set(r.i, r); }
    }
  } else for (const [idx, r] of rm) if (!want.has(idx) && le.has(r.k)) lc.set(idx, r);

  const abS = new Set<number>(), blS = new Set<number>(), lCols = new Map<number, number[]>();
  let lead = false, trail = false;
  for (const idx of lc.keys()) {
    const r = floor(idx / tc), c = idx % tc;
    if (r < w.r0) abS.add(r); else if (r >= w.r1) blS.add(r);
    if (c < w.c0) lead = true; else if (c >= w.c1) trail = true;
    let arr = lCols.get(r); if (!arr) lCols.set(r, arr = []); arr.push(c);
  }
  const asc = (a: number, b: number): number => a - b;
  for (const arr of lCols.values()) if (arr.length > 1) arr.sort(asc);
  const ab = [...abS].sort(asc), bl = [...blS].sort(asc);
  const fRow = ab.length ? ab[0] : w.r0, lEnd = bl.length ? bl[bl.length - 1] + 1 : w.r1;

  applyGridBox(s, w, lead, trail);
  let cur: Node | null = rep.a;
  _mv(el, ss, cur ? cur.nextSibling : el.firstChild);
  cur = ss;
  let gu = 0;
  const gap = (px: number): HTMLElement => {
    const g = gs[gu] ?? (gs[gu] = mkSpacer(s.d, p, 'grid-gap')); gu++;
    setSpacer(g, p, px); return g as HTMLElement;
  };
  const bands: number[] = [];
  for (let i = 0; i < ab.length; i++) {
    bands.push(ab[i]);
    const nx = i + 1 < ab.length ? ab[i + 1] : w.r0;
    if (nx > ab[i] + 1) bands.push(-(nx - (ab[i] + 1)));
  }
  for (let r = w.r0; r < w.r1; r++) bands.push(r);
  let pe = w.r1;
  for (let i = 0; i < bl.length; i++) { if (bl[i] > pe) bands.push(-(bl[i] - pe)); bands.push(bl[i]); pe = bl[i] + 1; }

  const visit = (r: number, off: readonly number[], par: HTMLElement, fn: (c: number, cell: Row) => void): void => {
    for (let i = 0; i < off.length && off[i] < w.c0; i++) { const x = lc.get(r * tc + off[i]); if (x) fn(off[i], x); }
    if (r >= w.r0 && r < w.r1) for (let c = w.c0; c < w.c1; c++) { const idx = r * tc + c; if (idx >= tt) break; const x = ensure(idx, c, par); if (x) fn(c, x); }
    for (let i = 0; i < off.length; i++) if (off[i] >= w.c1) { const x = lc.get(r * tc + off[i]); if (x) fn(off[i], x); }
  };

  if (isAria) {
    const keep = new Set<number>();
    for (let i = 0; i < bands.length; i++) if (bands[i] >= 0) keep.add(bands[i]);
    for (const [ri, rw] of gw) if (!keep.has(ri)) { rw.remove(); gw.delete(ri); }
    for (let bi = 0; bi < bands.length; bi++) {
      const b = bands[bi];
      if (b < 0) { cur = mvAfter(el, gap(-b * rs), cur); continue; }
      const off = lCols.get(b) ?? (EMPTY as readonly number[]);
      let rw = gw.get(b);
      if (!rw) { rw = s.d.createElement('div'); rw.setAttribute('role', 'row'); rw.setAttribute('data-wv-row', String(b)); gw.set(b, rw); }
      const mn = styleAriaRow(rw, b, w.c0, w.c1, cs, rs, self, w.is, off);
      cur = mvAfter(el, rw, cur);
      let cc: Node | null = null;
      visit(b, off, rw, (c, cell) => {
        if (cell.n) { if ((s.am & 4) === 0) setAttr(cell.n, ARIA_ATTRS[2], String(c + 1)); setCss(cell.n as HTMLElement, 'gridColumnStart', String(c - mn + 1)); }
        cc = moveAfter(h, rep, cc, rw!, cell.e);
      });
    }
  } else {
    const tracks = new Array<string>(bands.length + 2);
    tracks[0] = 'auto';
    for (let bi = 0; bi < bands.length; bi++) tracks[bi + 1] = bands[bi] < 0 ? 'auto' : `${rs}px`;
    tracks[bands.length + 1] = 'auto';
    setCss(el, 'gridTemplateRows', tracks.join(' '));
    setCss(ss as HTMLElement, 'gridRowStart', '1');
    const cSpan = max(1, w.c1 - w.c0), base = self && (w.is > 0 || lead) ? 2 : 1;
    for (let bi = 0; bi < bands.length; bi++) {
      const tn = String(bi + 2), b = bands[bi];
      if (b < 0) { const g = gap(-b * rs); setCss(g, 'gridRowStart', tn); cur = mvAfter(el, g, cur); continue; }
      visit(b, lCols.get(b) ?? (EMPTY as readonly number[]), el, (c, cell) => {
        const he = cell.n as HTMLElement | null;
        if (he) {
          setCss(he, 'gridRowStart', tn);
          if (c < w.c0) { setCss(he, 'gridColumnStart', '1'); setCss(he, 'marginInlineStart', `${self ? c * cs : (c - w.c0) * cs}px`); }
          else if (c >= w.c1) { setCss(he, 'gridColumnStart', String(base + cSpan)); const ox = (c - w.c1) * cs; setCss(he, 'marginInlineStart', ox > 0 ? `${ox}px` : ''); }
          else { setCss(he, 'gridColumnStart', String(base + (c - w.c0))); setCss(he, 'marginInlineStart', ''); }
        }
        cur = moveAfter(h, rep, cur, el, cell.e);
      });
    }
    setCss(es as HTMLElement, 'gridRowStart', String(bands.length + 2));
  }
  if (byK) for (const r of byK.values()) removeEntry(h, rep, r.e);
  while (gs.length > gu) gs.pop()!.remove();
  mvAfter(el, es, cur);
  return [fRow * rs, lEnd * rs];
}

function disposeGrid(el: HTMLElement, gw: Map<number, HTMLElement>, rm: boolean | 2): void {
  if (rm === true) for (const w of gw.values()) w.remove();
  gw.clear();
  const sn = savedContainers.get(el);
  if (sn) {
    savedContainers.delete(el);
    for (let i = 0; i < C_PROPS.length; i++) el.style[C_PROPS[i]] = sn.s[i];
    if (sn.ar) el.removeAttribute('aria-rowcount');
    if (sn.ac) el.removeAttribute('aria-colcount');
  }
}
// ── Core Lifecycle, Leases, Sticky & 1D Reconciliation ────────────────

function onEv(this: VState, e: Event): void {
  const t = e.type, rl = this.rl;
  if (t === 'scroll') schedScroll(this, true);
  else if (t === 'scrollend') this.sc?.(true);
  else if (t === 'resize') { refreshVp(this); refreshOrig(this); schedScroll(this); }
  else if (t === 'wheel' || t === 'keydown' || t === 'touchstart') {
    if (t !== 'touchstart') { rl.ik = 0; rl.td = false; }
    if (this.sa) cancelJump(this);
  } else if (t === 'pointerdown') {
    const r = this.sr;
    if (r) {
      const x = (e as PointerEvent).clientX, w = isWin(r);
      const l = w ? 0 : r.getBoundingClientRect().left + r.clientLeft;
      if (this.rt ? x <= l : x >= l + (w ? this.vw : r.clientWidth)) {
        rl.td = true; rl.ik = 1;
        if (this.sa) cancelJump(this);
      }
    }
  } else if (t === 'pointerup' || t === 'pointercancel') {
    rl.td = false;
  } else if (t === 'focusout' || t === 'toggle') {
    refreshLeases(this);
  } else {
    let r: Row | undefined;
    const tn = e.target as Node | null;
    if (tn) for (const row of this.rm.values()) if (row.n && hasDesc(row.n, tn)) { r = row; break; }
    if (r?.n) {
      if (t === 'compositionend') { const c = this.le.get(r.k); if (c) { c.c = false; refreshLeases(this); } }
      else { const f = t === 'focusin'; acquireLease(this, r.k, r.i, f, !f, f && hasPop(r.n)); }
    }
  }
}

function tableMeta(s: VState): void {
  if (s.p.ck !== CK_TBODY || s.th >= 0) return;
  const tb = s.el.closest('table') as HTMLTableElement | null;
  if (!tb) return;
  let th = 0;
  for (let c = tb.firstElementChild; c; c = c.nextElementSibling) {
    if (c.localName === 'thead') th += (c as HTMLTableSectionElement).rows.length;
  }
  s.th = th; s.tb = tb; s.ac |= +tb.hasAttribute('aria-rowcount') << 2;
}

function rowAria(s: VState, r: Row, g: number): void {
  setRowAria(r.n, g, s.tt, s.p.ck === CK_LIST, s.am, s.th);
}

function mkRow(s: VState, g: number, val: unknown, e: AotLeafRow | AotView, fromClient?: boolean): Row {
  const n = firstEl(s.rep, e);
  if (fromClient && n && s.rep.f === 1) for (let i = 0; i < 4; i++) if (n.hasAttribute(ARIA_ATTRS[i])) s.am |= 1 << i;
  const r: Row = { i: g, k: keyOf(s.rep, val, g), e, n };
  rowAria(s, r, g);
  return r;
}

function updRow(s: VState, r: Row, g: number, val: unknown, k: AotKey, full?: boolean): void {
  r.i = g; r.k = k;
  rebind(s, r.e, val, full);
  if (s.rep.f === 1) r.n = firstEl(s.rep, r.e);
  rowAria(s, r, g);
}

function hookProto(host: AotHost): void {
  let p: object | null = Object.getPrototypeOf(host);
  while (p && p !== HTMLElement.prototype && !Object.hasOwn(p, 'connectedCallback')) p = Object.getPrototypeOf(p);
  if (!p || p === HTMLElement.prototype || hookedProtos.has(p)) return;
  hookedProtos.add(p);
  const proto = p as { connectedCallback(): void; disconnectedCallback(): void };
  const oc = proto.connectedCallback, od = proto.disconnectedCallback;
  proto.connectedCallback = function (this: AotHost): void {
    oc.call(this);
    hostStates.get(this)?.forEach((s) => {
      if (s.su && !s.di) {
        s.su = false; attach(s);
        reconcileVp(s, true);
        if (s.sv > 0) {
          writeTop(s, s.sv);
          if (relTop(s) > 0) { s.lt = relTop(s); s.sv = 0; reconcileVp(s, true); }
        }
      }
    });
  };
  proto.disconnectedCallback = function (this: AotHost): void {
    hostStates.get(this)?.forEach((s) => {
      if (!s.su && !s.di) { s.su = true; s.sv = logTopOf(s, relTop(s) || s.lt || s.pv); detach(s); }
    });
    od.call(this);
  };
}

function mkState(host: AotHost, rep: AotRepeat, plan: VirtualPlanV1, el: HTMLElement, items: readonly unknown[]): VState {
  hookProto(host);
  const doc = host.ownerDocument, gr = plan.m === MODE_GRID, sp = plan.ct !== undefined;
  const s: VState = {
    h: host, d: doc, rep, p: plan, el,
    an: Array.isArray(plan.sr) ? ((rep.vs as HTMLElement | null) ?? null) : null,
    sp, gr, am: ariaMask(rep, items),
    ac: +el.hasAttribute('aria-rowcount') | (+el.hasAttribute('aria-colcount') << 1),
    th: -1, rs: 1, cs: 1, vh: 600, vw: 800, rh: 0, cw: 0, rt: false, vi: true,
    ss: mkSpacer(doc, plan, `${gr ? 'grid-' : ''}start`),
    es: mkSpacer(doc, plan, `${gr ? 'grid-' : ''}end`),
    gs: [], rm: new Map(), gw: new Map(), le: new Map(),
    me: plan.m === MODE_MEASURED ? mkMeasured(1, sp) : null,
    rl: { o: 0, lp: 0, ik: 0, td: false, rb: false },
    ws: 0, we: 0, tt: 0, ds: 0, it: EMPTY, ai: -1, ao: 0, pi: plan.an === ANCHOR_END, pf: 0, cl: 0, cf: 0,
    cx: () => { s.cf = 0; s.cl = 0; },
    oy: 0, ox: 0, lt: 0, lx: 0, ts: 0, vl: 0, lk: '', rf: 0, sj: 0, sv: 0, pv: 0, sb: 0, si: -1,
    handleEvent: onEv,
  };
  initPitch(s);
  if (s.me) mReset(s.me, 0, sp, s.rs);
  let set = hostStates.get(host);
  if (!set) hostStates.set(host, set = new Set());
  set.add(s);
  return s;
}

function bindEv(s: VState, r: HTMLElement | Window, on: boolean): void {
  const m = on ? 'addEventListener' : 'removeEventListener', opt = on ? PASSIVE : undefined;
  for (const t of ROOT_SCROLL_EVS) r[m](t, s, opt);
  // Capture input events on the scroll root so a descendant's target/bubble
  // handler starting $scrollToIndex is never cancelled by its own event.
  for (const t of ROOT_INPUT_EVS) r[m](t, s, on ? PASSIVE_CAP : true);
  const w = s.d.defaultView ?? window;
  w[m]('pointerup', s, opt); w[m]('pointercancel', s, opt);
  if (isWin(r)) r[m]('resize', s, opt);
  for (const t of EL_EVS) s.el[m](t, s);
  s.el[m]('toggle', s, true);
}

function obsPrev(s: VState, r: HTMLElement | Window, mo?: MutationObserver | null): void {
  const stop: Node | null = isWin(r) ? s.d.body : r;
  for (let c: Node | null = s.el; c && c !== stop; c = parentOf(c)) {
    if (c.parentNode) mo?.observe(c.parentNode, { childList: true });
    for (let pr = (c as Element).previousElementSibling; pr; pr = pr.previousElementSibling) s.so?.observe(pr);
  }
}

function attach(s: VState): void {
  ensureCss(s.el);
  if (!s.an && typeof s.p.sr === 'string') s.an = findById(s.el, s.p.sr);
  tableMeta(s);
  setAttr(s.el, 'data-wv-list', '');
  if (s.tb) setAttr(s.tb, 'data-wv-table', '');
  const r: HTMLElement | Window = s.p.sr === 1 ? (s.d.defaultView ?? window) : (s.an ?? s.el);
  s.sr = r;
  refreshVp(s);
  if (s.p.ru || s.p.cu) {
    initPitch(s);
    if (!s.pr) {
      const p = s.d.createElement('span');
      p.setAttribute('aria-hidden', 'true'); p.setAttribute('role', 'presentation'); p.setAttribute('data-wv-probe', '');
      p.style.blockSize = s.p.ru ? `${s.p.rs * 10}${s.p.ru}` : '0px';
      p.style.inlineSize = s.p.cu ? `${(s.p.cs ?? s.p.rs) * 10}${s.p.cu}` : '0px';
      s.pr = p;
    }
    const h = s.p.ck === CK_TBODY ? s.ss.firstElementChild : s.ss;
    if (h && s.pr.parentNode !== h) h.appendChild(s.pr);
  }
  refreshOrig(s);
  bindEv(s, r, true);
  const t = isWin(r) ? s.d.body : r;
  if (typeof ResizeObserver === 'function') {
    s.so = new ResizeObserver((list) => {
      if (s.di || s.su) return;
      let res = false, inv = false;
      for (const e of list) {
        const tg = e.target, b = e.borderBoxSize?.[0];
        const iw = b ? b.inlineSize : e.contentRect.width, ih = b ? b.blockSize : e.contentRect.height;
        if (tg === s.pr) {
          const nr = s.p.ru ? ih / 10 : 0, nc = s.p.cu ? iw / 10 : 0;
          if (nr > 0 && abs(nr - s.rs) > 0.01) { s.rs = nr; inv = true; }
          if (nc > 0 && abs(nc - s.cs) > 0.01) { s.cs = nc; inv = true; }
        } else if (iw > 0 || ih > 0 || (tg !== s.el && tg !== t)) {
          if (s.me && tg === s.el && iw > 0) { if (s.cw > 0 && abs(iw - s.cw) > 1) inv = true; s.cw = iw; }
          res = true;
        } else if (tg === s.el && s.sr === s.el) s.sv = s.lt || s.pv;
      }
      const { vh, vw, oy, ox } = s;
      if (res) {
        refreshVp(s); refreshOrig(s);
        if (s.sr === s.el && s.sv > 0) {
          if (relTop(s) > 0) s.sv = 0;
          else { writeTop(s, s.sv); if (relTop(s) > 0) { s.sv = 0; reconcileVp(s, true); } }
        }
      }
      if (inv) { if (s.me) mReset(s.me, s.tt, s.sp, s.rs); reconcileVp(s, true); }
      else if (res && (s.vh !== vh || s.vw !== vw || abs(s.oy - oy) > 0.5 || abs(s.ox - ox) > 0.5)) schedScroll(s);
    });
    const box = { box: 'border-box' as const };
    if (t) s.so.observe(t);
    if (s.me && s.el !== t) s.so.observe(s.el, box);
    if (s.pr) s.so.observe(s.pr, box);
  }
  if (r !== s.el) {
    if (typeof MutationObserver === 'function') {
      s.mo = new MutationObserver((recs) => {
        if (s.di || s.su) return;
        for (const rec of recs) for (const n of rec.removedNodes) if (n.nodeType === 1) s.so?.unobserve(n as Element);
        obsPrev(s, r);
        const { oy, ox } = s; refreshOrig(s);
        if (abs(s.oy - oy) > 0.5 || abs(s.ox - ox) > 0.5) schedScroll(s);
      });
    }
    obsPrev(s, r, s.mo);
    if (typeof IntersectionObserver === 'function') {
      s.io = new IntersectionObserver((list) => {
        const en = list[list.length - 1];
        if (s.di || s.su || !en) return;
        s.vi = en.isIntersecting; refreshOrig(s, en);
        if (s.vi && s.pd) { s.pd = false; reconcileVp(s, true); }
      }, { root: isWin(r) ? null : r, rootMargin: '100% 0px' });
      s.io.observe(s.el);
    }
  }
}

function detach(s: VState): void {
  cancelJump(s); clrPg(s); clrCl(s); cAF(s.rf); s.rf = 0;
  if (s.me) mUnobs(s.me);
  if (s.sr) {
    bindEv(s, s.sr, false); s.rl.td = false; s.sr = null;
    let k = 0;
    hostStates.get(s.h)?.forEach((o) => { if (o.sr) k |= +(o.el === s.el) | (+(o.tb === s.tb) << 1); });
    if (!(k & 1)) s.el.removeAttribute('data-wv-list');
    if (s.tb && !(k & 2)) s.tb.removeAttribute('data-wv-table');
  }
  s.so?.disconnect(); s.io?.disconnect(); s.mo?.disconnect();
  s.so = s.io = s.mo = null;
}

function schedScroll(s: VState, ev?: boolean): void {
  if (s.di || s.su) return;
  if (ev) {
    if (s.pg || s.me?.um) {
      clrPg(s);
      const cur = relTop(s);
      if (cur < s.lt && cur >= domMax(s) - 1.5 && (!s.gr || abs(relLeft(s) - s.lx) <= 1.5)) return;
    }
    if (s.sa && !s.sc && !isOwnTop(s, relTop(s))) cancelJump(s);
  }
  if (s.io && !s.vi) { s.pd = true; return; }
  if (s.rf) return;
  s.rf = rAF((now) => {
    s.rf = 0;
    if (s.di || s.su) return;
    const cur = relTop(s);
    if (s.sa && !s.sc && !isOwnTop(s, cur)) cancelJump(s);
    if (s.sv > 0 && (cur > 0 || s.el.clientHeight > 0)) s.sv = 0;
    if (s.gr) s.lx = relLeft(s);
    const dt = max(1, now - s.ts);
    s.vl = dt < 200 ? ((cur - s.lt) / dt) * 8.33 : 0;
    s.pv = cur === 0 && s.lt > 0 ? s.lt : 0;
    if (s.me && cur < s.lt && cur >= domMax(s) - 1.5) {
      s.cl = max(s.cl, s.lt);
      if (!s.cf) s.cf = rAF(s.cx);
    }
    s.lt = cur; s.ts = now;
    if (s.p.an === ANCHOR_END) s.pi = (maxP(s) - cur) <= 2;
    reconcileVp(s, false, false, cur);
  });
}

function loadData(s: VState, items: readonly unknown[], seed?: VirtualSeedV1): void {
  const tot = s.p.ct ? toInt(readPath(s.h, s.p.ct, s.rep.s), seed?.total ?? items.length) : items.length;
  s.it = items; s.tt = tot;
  s.ds = s.p.st ? min(toInt(readPath(s.h, s.p.st, s.rep.s), seed?.start ?? 0), tot) : 0;
  if (items.length && !authoredAriaCache.has(s.rep.b as object)) s.am = ariaMask(s.rep, items);
}

function hasItem(s: VState, g: number): boolean { const l = s.sp ? g - s.ds : g; return g >= 0 && g < s.tt && l >= 0 && l < s.it.length; }
function itemAt(s: VState, g: number): unknown { return s.it[s.sp ? g - s.ds : g]; }
function findKey(s: VState, k: AotKey): number {
  for (let i = 0; i < s.it.length; i++) { const g = s.sp ? s.ds + i : i; if (keyOf(s.rep, s.it[i], g) === k) return g; }
  return -1;
}

function syncRs(s: VState): void {
  if (s.rep.f === 1) s.rep.vst = s.st ? (s.st.e as AotView) : undefined;
  const rs = s.rep.rs as (AotLeafRow | AotView)[];
  rs.length = s.rm.size;
  let i = 0;
  for (const r of s.rm.values()) rs[i++] = r.e;
}

function acquireLease(s: VState, k: AotKey, i: number, f: boolean, c: boolean, p: boolean): void {
  const cur = s.le.get(k);
  if (cur) { cur.i = i; cur.f ||= f; cur.c ||= c; cur.p ||= p; return; }
  if (s.le.size >= MAX_LEASES) for (const [lk, info] of s.le) if (!info.f && !info.c) { s.le.delete(lk); break; }
  if (s.le.size < MAX_LEASES || f || c) s.le.set(k, { i, f, c, p });
}

function refreshLeases(s: VState): void {
  if (!s.le.size) return;
  const act = activeEl(s.d);
  for (const [k, info] of s.le) {
    const r = s.rm.get(info.i), el = r?.k === k ? r.n : null;
    if (!el?.isConnected) { s.le.delete(k); continue; }
    info.f = hasDesc(el, act); info.p = hasPop(el);
    if (!info.f && !info.c && !info.p) s.le.delete(k);
  }
}

function recoverFocus(s: VState, dk: AotKey, di: number): void {
  const ti = s.tt === 0 ? -1 : min(di, s.tt - 1);
  if (ti >= 0 && !s.rm.has(ti) && hasItem(s, ti)) void scrollIdx(s, ti, { align: 'nearest', behavior: 'instant', focus: false });
  const r = ti >= 0 ? s.rm.get(ti) : undefined;
  focusRow(r?.n ?? null, s.el);
  const detail: VirtualFocusRecoveredDetail & { targetKey?: AotKey } = { deletedKey: dk, targetIndex: ti };
  if (r) detail.targetKey = r.k;
  if (s.h.dispatchEvent(new CustomEvent<VirtualFocusRecoveredDetail>('virtualfocusrecovered', { detail, bubbles: true, composed: true, cancelable: true }))) {
    announce(s.d, `Item removed. ${ti >= 0 ? `Focus moved to item ${ti + 1} of ${s.tt}.` : 'List is empty.'}`);
  }
}

function findSticky(s: VState, before: number): number {
  const lim = min(before, s.it.length);
  if (lim <= s.sb && s.si < lim) return (s.sb = lim, s.si);
  const fn = s.rep.vsk;
  if (!fn) return -1;
  const probe: AotScope = { n: s.rep.f === 1 ? s.rep.iv : '', v: undefined, p: s.rep.s };
  const stop = lim > s.sb ? s.sb : 0;
  let hit = stop ? s.si : -1;
  for (let i = lim - 1; i >= stop; i--) { probe.v = s.it[i]; if (fn(s.h, probe)) { hit = i; break; } }
  return (s.sb = lim, s.si = hit);
}
function emitRange(s: VState, start: number, end: number, os: number, oe: number): void {
  const ev = new CustomEvent<VirtualRangeDetail>('virtual-range', {
    detail: { start, end, overscanStart: os, overscanEnd: oe, total: s.tt }, bubbles: true, composed: true,
  });
  if (s.p.rh) {
    const [fnName, specs] = s.p.rh;
    const fn = (s.h as unknown as Record<string, unknown>)[fnName];
    if (typeof fn === 'function') {
      fn.apply(s.h, specs.map((a) => (
        a[0] === 'e' ? ev : a[0] === 'p' ? readPath(s.h, String(a[1]), s.rep.s) : a[0] === 'b' ? a[1] === 1 : a[0] === 'z' ? null : a[1]
      )));
    }
  }
  s.h.dispatchEvent(ev);
}

function maybeRange(s: VState, vs: number, ve: number, os: number, oe: number): void {
  const k = `${os}:${oe}:${s.tt}`;
  if (k === s.lk) return;
  s.lk = k;
  emitRange(s, vs, ve, os, oe);
}

function applySpacers(s: VState, spx: number, epx: number, tot: number, rl: Rail | null): void {
  const lim = min(tot, SAFE_NATIVE_EXTENT_PX);
  const top = rl ? railOff(rl, spx) : min(spx, lim);
  setSpacer(s.ss, s.p, top);
  setSpacer(s.es, s.p, max(0, lim - max(top, rl ? railOff(rl, epx) : epx)));
  if (rl?.rb) writeTop(s, rl.lp);
}

function reconcileVp(s: VState, force: boolean, dc = false, phys?: number, full?: boolean): void {
  if (s.di || s.su) return;
  if (s.le.size) refreshLeases(s);
  const tot = s.tt, vh = s.vh, totP = totPx(s);
  if (phys === undefined) { phys = relTop(s); if (s.gr) s.lx = relLeft(s); }
  else if (dc && s.sr === s.el) phys = min(phys, maxP(s, totP));
  s.lt = phys;
  if (s.tb && !(s.ac & 4) && tot > 0) setAttr(s.tb, 'aria-rowcount', String(s.th + tot));

  const ov = s.p.ov;
  const oTr = ov !== undefined ? min(MAX_OV, max(0, ov)) : REST_OV;
  const oLd = ov !== undefined ? oTr : min(MAX_VEL_OV, ceil(REST_OV + (abs(s.vl) / max(1, s.rs)) * 3));
  const ob = s.vl >= 0 ? oTr : oLd, oa = s.vl >= 0 ? oLd : oTr;

  const rl = actRail(s, totP);
  const logTop = rl ? railBegin(rl, phys, vh, totP) : phys;
  const rb = !!rl?.rb;

  if (s.gr) {
    const tc = tCols(s), gw = gridWin(s, tc, logTop, s.lx, ob, oa), prev = s.lw;
    if (!force && !dc && !rb && !s.le.size && prev && gw.r0 === prev.r0 && gw.r1 === prev.r1 && gw.c0 === prev.c0 && gw.c1 === prev.c1) return;
    s.lw = gw; s.ws = gw.r0 * tc; s.we = min(tot, gw.r1 * tc);
    if (s.sp) maybeRange(s, s.ws, s.we, s.ws, s.we);
    const [b0, b1] = reconcileGrid(s, tc, gw, dc, full);
    applySpacers(s, b0, b1, totP, rl);
    syncRs(s);
    return;
  }

  let vs = 0, ve = 0, rs = 0, re = 0;
  if (tot > 0) { vs = idxAt(s, logTop); ve = min(tot, idxAt(s, logTop + vh) + 1); rs = max(0, vs - ob); re = min(tot, ve + oa); }
  s.ai = vs; s.ao = offOf(s, vs);
  if (hasItem(s, vs)) s.ak = keyOf(s.rep, itemAt(s, vs), vs);
  if (s.sp && tot > 0) maybeRange(s, vs, ve, rs, re);
  if (!force && !rb && rs === s.ws && re === s.we && !s.le.size) return;
  reconcile1D(s, rs, re, tot, totP, rl, full);
}

function reconcile1D(s: VState, rs: number, re: number, tot: number, totP: number, rl: Rail | null, full?: boolean): void {
  const hasSt = !!s.rep.vsk && !s.sp;
  const abv: number[] = [], blw: number[] = [], lSet = new Set<number>();
  for (const [k, info] of s.le) {
    let idx = info.i;
    if (!(hasItem(s, idx) && keyOf(s.rep, itemAt(s, idx), idx) === k)) { const g = findKey(s, k); idx = g >= 0 ? g : (s.sp ? idx : -1); }
    if (idx < 0 || idx >= tot) continue;
    info.i = idx; lSet.add(idx);
    if (idx < rs) abv.push(idx); else if (idx >= re) blw.push(idx);
  }
  const asc = (a: number, b: number): number => a - b;
  blw.sort(asc);

  let sIdx = hasSt && rs > 0 ? findSticky(s, rs) : -1;
  if (sIdx >= 0 && lSet.has(sIdx)) sIdx = -1;

  const reuse = (s.p.fl & FLAG_FLAT) !== 0 && !hasSt && !lSet.size && !s.sp && s.we > s.ws && re > rs;
  const pool: Row[] = [], next = new Map<number, Row>();
  for (const [idx, row] of s.rm) {
    if ((idx >= rs && idx < re && hasItem(s, idx)) || lSet.has(idx)) next.set(idx, row);
    else if (reuse) pool.push(row);
    else removeEntry(s.h, s.rep, row.e);
  }
  const mount = (g: number, val: unknown): Row => mkRow(s, g, val, createEntry(s.h, s.rep, val, s.el), true);
  const ensure = (g: number): void => {
    if (next.has(g) || !hasItem(s, g)) return;
    const val = itemAt(s, g), row = pool.pop();
    if (row) updRow(s, row, g, val, keyOf(s.rep, val, g), full);
    next.set(g, row ?? mount(g, val));
  };
  for (const i of abv) ensure(i);
  for (let i = rs; i < re; i++) ensure(i);
  for (const i of blw) ensure(i);
  for (const r of pool) removeEntry(s.h, s.rep, r.e);

  if (s.st && s.st.i !== sIdx) { removeEntry(s.h, s.rep, s.st.e); s.st = null; }
  if (sIdx >= 0 && !s.st) s.st = mount(sIdx, itemAt(s, sIdx));

  let pd = 0;
  if (s.me && s.sp) {
    pd = mPrune(s.me, next, s.ai);
    if (pd) totP = totPx(s);
  }

  _mv(s.el, s.ss, s.rep.a ? s.rep.a.nextSibling : s.el.firstChild);
  let cur: Node | null = s.ss, gu = 0;
  for (const g of s.gs) g.remove();
  if (s.st) abv.push(s.st.i);
  abv.sort(asc);

  let fi = rs, pe = -1;
  const place = (idx: number, r: Row | undefined): void => {
    if (!r) return;
    if (pe < 0) fi = idx;
    else {
      const px = offOf(s, idx) - offOf(s, pe);
      if (px > 0) {
        const sp = s.gs[gu] ?? (s.gs[gu] = mkSpacer(s.d, s.p, 'gap')); gu++;
        setSpacer(sp, s.p, px); _mv(s.el, sp, cur!.nextSibling); cur = sp;
      }
    }
    cur = moveAfter(s.h, s.rep, cur, s.el, r.e);
    pe = idx + 1;
  };
  for (const i of abv) place(i, i === s.st?.i ? s.st : next.get(i));
  for (let i = rs; i < re; i++) place(i, next.get(i));
  for (const i of blw) place(i, next.get(i));

  s.gs.length = gu;
  _mv(s.el, s.es, cur!.nextSibling);
  const prevLog = rl ? rl.o + rl.lp : s.lt;
  if (pd) {
    const prevRl = rl;
    rl = actRail(s, totP);
    if (rl && (s.pi || prevLog > 0 || s.p.an === ANCHOR_END)) {
      const tgt = s.pi ? max(0, totP - s.vh) : max(0, min(max(0, totP - s.vh), prevLog + pd));
      const maxPh = max(1, SAFE_NATIVE_EXTENT_PX - s.vh);
      const no = clampOrig(rl.o, totP), np = tgt - no;
      const inBand = prevRl && !s.pi && np >= 0 && np <= maxPh
        && (rl.td || ((np >= RAIL_LOW || no === 0) && (np <= RAIL_HIGH || no + SAFE_NATIVE_EXTENT_PX >= totP)));
      if (inBand) {
        rl.o = no; rl.lp = np;
        rl.rb = rl.rb || np !== s.lt;
      } else {
        railJump(rl, tgt, s.vh, totP);
        rl.rb = rl.rb || rl.lp !== s.lt;
      }
    } else if (prevRl && !rl) {
      prevRl.o = 0; prevRl.rb = false;
    }
  }
  applySpacers(s, offOf(s, fi), offOf(s, pe < 0 ? fi : pe), totP, rl);
  // Apply sparse prune scroll adjustment only after rows and spacers reflect
  // totP so reading/writing scrollTop cannot clamp against a collapsed DOM.
  if (pd && !rl) {
    if (s.pi) toBottom(s);
    else {
      const t = prevLog > 0 || s.p.an === ANCHOR_END ? max(0, prevLog + pd) : prevLog;
      if (t !== s.lt) writeTop(s, t);
    }
  }
  s.rm = next; s.ws = rs; s.we = re;
  syncRs(s);

  if (s.me) {
    mObs(s.me, s.d, s.rm.values(), (da) => {
      if (s.di || s.su) return;
      if (s.sa && !s.sc && !isOwnTop(s, relTop(s))) cancelJump(s);
      if (s.pi) {
        const cur = relTop(s);
        if (cur < domMax(s) - 2 && cur < s.lt - 2) s.pi = false;
      }
      if (!s.pi && !s.sc) shiftScroll(s, da);
      clrCl(s);
      reconcileVp(s, true);
      if (s.pi) toBottom(s);
    }, () => s.ai);
  }
}

function layH(el: Element, keep = -1): number {
  const oh = (el as HTMLElement).offsetHeight;
  if (keep >= 0 && abs(oh - keep) <= 0.5) return keep;
  const gh = el.getBoundingClientRect().height;
  return abs(gh - oh) <= 0.5 ? gh : oh ?? gh;
}

function boxH(el: Element): number {
  const cs = el.ownerDocument?.defaultView?.getComputedStyle?.(el);
  if (cs) {
    if (cs.display === 'none') return 0;
    const h = parseFloat(cs.height);
    if (Number.isFinite(h)) {
      return cs.boxSizing === 'border-box' ? h
        : h + (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.paddingBottom) || 0)
          + (parseFloat(cs.borderTopWidth) || 0) + (parseFloat(cs.borderBottomWidth) || 0);
    }
  }
  return layH(el);
}

function syncData(s: VState, items: readonly unknown[], full?: boolean): void {
  if (s.di) return;
  const wa = !!s.sr;
  if (!wa && s.h.isConnected) attach(s);

  const preTop = wa && s.sa && !s.sc ? relTop(s) : -1;
  if (preTop >= 0 && !isOwnTop(s, preTop)) cancelJump(s);

  const prevIt = s.it, prevTot = s.tt;
  const outer = s.an === s.sr && s.an !== s.el && !s.gr && !s.sp && !s.pi ? s.an : null;
  const vis = !!outer?.clientHeight;
  if (vis) refreshOrig(s);
  const befH = vis && s.me ? layH(s.el) : 0;
  const ext = outer ? totPx(s) : 0;
  const top = outer && !actRail(s, ext) ? outer.scrollTop - s.oy : -1;
  let pAi = s.ai, pAk = s.ak, pAo = pAi >= 0 ? offOf(s, pAi) : s.ao;
  if (outer && top >= 0 && top < ext && prevTot > 0) {
    const li = idxAt(s, top);
    if (hasItem(s, li)) { pAi = li; pAk = keyOf(s.rep, itemAt(s, li), li); pAo = offOf(s, li); }
  }

  loadData(s, items);
  s.sb = 0; s.si = -1;
  const tot = s.tt, ds = s.ds;

  let dk: AotKey | undefined, di = -1;
  for (const [k, info] of s.le) {
    const g = findKey(s, k);
    if (g >= 0) { info.i = g; continue; }
    if (!s.sp || info.i >= tot || (info.i >= ds && info.i < ds + items.length)) {
      if (info.f && di < 0) { dk = k; di = info.i; }
      s.le.delete(k);
    }
  }
  if (s.st) { removeEntry(s.h, s.rep, s.st.e); s.st = null; }
  if (s.me && (tot !== prevTot || (!s.sp && items !== prevIt))) {
    mReset(s.me, tot, s.sp, s.rs, s.sp ? undefined : prevIt, s.sp ? undefined : items, s.rep);
  }

  let shift = 0, kept = false;
  if (!s.sp && !s.gr && pAk !== undefined && pAi >= 0 && items !== prevIt) {
    const ni = findKey(s, pAk);
    if (ni >= 0) { kept = true; shift = offOf(s, ni) - pAo; s.ai = ni; }
  }

  if (!s.gr && s.rm.size) {
    const byK = new Map<AotKey, Row>();
    for (const r of s.rm.values()) byK.set(r.k, r);
    const rem = new Map<number, Row>();
    for (let i = 0; i < items.length && byK.size; i++) {
      const g = s.sp ? ds + i : i; if (g >= tot) break;
      const k = keyOf(s.rep, items[i], g), ex = byK.get(k);
      if (ex) { byK.delete(k); updRow(s, ex, g, items[i], k, full); rem.set(g, ex); }
    }
    for (const [k, r] of byK) if (s.sp && s.le.has(k)) rem.set(r.i, r); else removeEntry(s.h, s.rep, r.e);
    s.rm = rem;
  }

  const past = top > 0 && top >= ext;
  let nExt = outer ? totPx(s) : 0;
  if (outer && (kept || past) && top >= 0 && !actRail(s, nExt)) {
    let tgt = top > 0 || s.p.an === ANCHOR_END ? max(0, top + (past ? nExt - ext : shift)) : 0;
    const pRm = s.rm, me = s.me;
    reconcileVp(s, true, true, tgt, full);
    if (past && me && vis) {
      for (const r of s.rm.values()) if (r.n) mSet(me, r.i, layH(r.n, pRm.get(r.i) === r ? mSz(me, r.i) : -1));
      nExt = totPx(s);
      tgt = max(0, top + layH(s.el) - befH);
    }
    const rNow = actRail(s, nExt);
    const nearEnd = !past && (ext !== nExt || !!me) && top + s.vh >= min(ext, nExt);
    if ((rNow || tgt !== top || nearEnd) && outer.scrollTop !== s.oy + tgt) writeTop(s, tgt);
    if (rNow) reconcileVp(s, true, true, tgt, full);
  } else if (!s.pi && shift) {
    shiftScroll(s, shift, true);
  } else {
    const phys = s.pi && !actRail(s)
      ? maxP(s)
      : (outer && top >= 0 ? top : (s.sa && preTop >= 0 ? preTop : (wa && !s.rf && !s.pd && !s.sa ? s.lt : undefined)));
    reconcileVp(s, true, true, phys, full);
  }

  const sr = s.sr as HTMLElement | null;
  if (s.rh > s.vh && sr && !isWin(sr) && sr.scrollHeight > sr.clientHeight + 2) { refreshVp(s); reconcileVp(s, true); }
  if (s.pi) toBottom(s);
  if (di >= 0) recoverFocus(s, dk!, di);
  if (s.sw && hasItem(s, s.sw.i)) { const w = s.sw; s.sw = null; reconcileVp(s, true, false, s.lt); w.r(true); }
}

// ── Programmatic Scroll, Disposal, SSR Adoption & Engine ────────────

function alignTop(off: number, sz: number, vh: number, align: string, cur: number, maxS: number): number {
  const end = off + sz - vh;
  const n = align === 'start' ? off : align === 'end' ? end : align === 'center' ? off - (vh - sz) / 2
    : (off <= cur && off + sz >= cur + vh) ? cur
    : off < cur ? (sz > vh ? end : off)
    : off + sz > cur + vh ? (sz > vh ? off : end) : cur;
  return max(0, min(maxS, n));
}

function waitRend(s: VState): Promise<void> {
  const fn = (s.h as unknown as { $whenRendered?: (cb?: () => void) => Promise<void> }).$whenRendered;
  if (typeof fn !== 'function') return Promise.resolve();
  let p: Promise<void>;
  try { p = fn.call(s.h, NOOP).catch(NOOP); } catch { return Promise.resolve(); }
  return new Promise((res) => {
    const done = (): void => { if (s.rw === done) s.rw = null; res(); };
    s.rw = done;
    void p.then(done);
  });
}

async function scrollIdx(s: VState, index: number, opts: VirtualScrollToOptions = {}): Promise<boolean> {
  if (s.di || s.tt <= 0) return false;
  cancelJump(s);
  const jid = ++s.sj, dead = (): boolean => !!s.di || s.sj !== jid;
  s.vi = true; s.pd = false; s.sa = true; refreshOrig(s);
  try {
    const ci = max(0, min(s.tt - 1, floor(index))), align = opts.align ?? 'nearest', beh = opts.behavior ?? 'auto';
    const vh = s.vh, tc = s.gr ? tCols(s) : 1;
    const tOff = s.gr ? floor(ci / tc) * s.rs : offOf(s, ci), rSz = s.gr ? s.rs : szOf(s, ci);
    const tot = totPx(s), maxS = (t: number): number => max(0, t - vh);
    const nxt = alignTop(tOff, rSz, vh, align, logTopOf(s), maxS(tot));
    const rl = actRail(s, tot);
    const physTop = rl ? railJump(rl, nxt, vh, tot) : nxt;
    const effBeh: ScrollBehavior = rl?.rb ? 'instant' : beh;

    let physLeft: number | undefined;
    if (s.gr && s.p.cs) {
      const co = (ci % tc) * s.cs, cl = abs(relLeft(s));
      if (co < cl || co + s.cs > cl + s.vw) physLeft = max(0, co - floor((s.vw - s.cs) / 2));
    }
    const r = s.sr;
    if (writeTop(s, physTop, effBeh, physLeft) && r) {
      if (!await waitSmooth(s, r, max(0, s.oy + physTop), physLeft !== undefined ? max(0, s.ox + physLeft) : undefined) || dead()) return false;
    }
    if (s.p.an === ANCHOR_END) s.pi = ci === s.tt - 1;
    reconcileVp(s, true);
    if (dead()) return false;
    if (s.sp && !hasItem(s, ci)) {
      const hi = min(s.tt, ci + 40);
      emitRange(s, ci, hi, ci, hi);
      if (dead()) return false;
      if (!hasItem(s, ci) && (!await new Promise<boolean>((res) => { s.sw = { i: ci, r: res }; }) || dead())) return false;
    }
    await waitRend(s);
    if (dead() || (s.sa && !isOwnTop(s, relTop(s)))) return false;
    if (s.me) {
      let settled = false, idle = 0;
      for (let pass = 0; pass < 128; pass++) {
        let ch = false, da = 0;
        if (s.el.clientWidth || s.el.clientHeight) {
          for (const row of s.rm.values()) {
            if (!row.n?.isConnected) continue;
            const d = mSet(s.me, row.i, boxH(row.n));
            if (d) { ch = true; if (row.i < s.ai) da += d; }
          }
          s.me.um = false;
        }
        if (da && !s.pi && align === 'nearest') shiftScroll(s, da);
        const nt = totPx(s), cur = logTopOf(s), nl = alignTop(offOf(s, ci), szOf(s, ci), vh, align, cur, maxS(nt));
        const moved = abs(nl - cur) > 1 || !s.rm.has(ci);
        if (!ch && !moved) { settled = true; break; }
        if (ch) idle = 0;
        else if (++idle >= 4) break;
        if (moved) {
          const nrl = actRail(s, nt);
          writeTop(s, nrl ? railJump(nrl, nl, vh, nt) : nl);
        }
        reconcileVp(s, true);
        if (dead()) return false;
        if ((pass & 7) === 7) {
          await new Promise<void>((res) => {
            let id = 0;
            const done = (): void => { if (s.rw === done) s.rw = null; if (id) { cAF(id); id = 0; } res(); };
            s.rw = done;
            id = rAF(done);
          });
          if (dead() || (s.sa && !isOwnTop(s, relTop(s)))) return false;
        }
        await waitRend(s);
        if (dead() || (s.sa && !isOwnTop(s, relTop(s)))) return false;
      }
      if (!settled) return false;
    }
    const row = s.rm.get(ci);
    if (opts.focus && row) focusRow(row.n, s.el);
    return !!row;
  } finally {
    if (s.sj === jid) s.sa = false;
  }
}

function disposeState(s: VState, rm: boolean | 2): void {
  if (s.di) return;
  s.di = true; detach(s);
  if (s.me) { mUnobs(s.me); s.me.doc = null; s.me.b = null; s.me = null; }
  if (s.st) {
    if (s.rep.f === 1) disposeView(s.h, s.st.e as AotView, rm);
    else if (rm === true) removeEntry(s.h, s.rep, s.st.e);
    s.st = null;
  }
  if (s.rep.f === 1) s.rep.vst = undefined;
  for (const r of s.rm.values()) {
    if (s.rep.f === 1) disposeView(s.h, r.e as AotView, rm);
    else if (rm === true) removeEntry(s.h, s.rep, r.e);
  }
  s.rm.clear(); s.le.clear();
  if (s.gr) disposeGrid(s.el, s.gw, rm);
  if (rm === true) { s.pr?.remove(); for (const g of s.gs) g.remove(); s.ss.remove(); s.es.remove(); }
  s.rep.ve = null; s.pr = null; s.gs.length = 0;
  const set = hostStates.get(s.h);
  set?.delete(s);
  if (set && !set.size) hostStates.delete(s.h);
}

function hydrateRow(s: VState, par: HTMLElement, g: number, start: Comment, end: Node | null, hasCol: boolean): Row | null {
  const rep = s.rep, known = hasCol && hasItem(s, g);
  if (!known) s.h.$us = true;
  const val = known ? itemAt(s, g) : undefined;
  if (rep.f === 0) { const r = rep.b.y(start, val, known); return r ? { i: g, k: keyOf(rep, val, g), e: r, n: r.n } : null; }
  const sc: AotScope = { n: rep.iv, v: val, p: rep.s, b: rep.b, k: known, pr: s.h.$i(rep.col, rep.s) };
  const ch = rep.b.y(s.h, par, sc, start, end);
  ch.p = rep.o;
  registerHydratedRange(ch, start, end);
  return { i: g, k: keyOf(rep, val, g), e: ch, n: firstEl(rep, ch) };
}

function pickState(h: AotHost, tgt?: number | Element): VState | undefined {
  const set = hostStates.get(h);
  if (!set?.size) return;
  let i = 0;
  for (const s of set) {
    if (tgt === undefined || (typeof tgt === 'number' ? i === tgt : s.el === tgt || s.an === tgt || s.sr === tgt)) return s;
    i++;
  }
}

setAotVirtualEngine({
  hydrate(host: AotHost, rep: AotRepeat, marker: SSRRepeatRange | undefined, items: readonly unknown[], hasCol: boolean, stale: Node[]): boolean {
    const plan = rep.vp, c = rep.c;
    if (!plan || !c || c.nodeType !== 1) return false;
    const el = c as HTMLElement;
    snapSeeds(el.getRootNode() as ParentNode, el.ownerDocument);
    const anc = rep.a, endM = marker?.end ?? null;
    if (endM) stale.push(endM);
    const seed = consumeSeed(anc, endM);
    const s = mkState(host, rep, plan, el, items);
    loadData(s, items, seed);
    if (s.me) mReset(s.me, s.tt, s.sp, s.rs);
    rep.vh = s; rep.ve = endM ?? s.es; rep.y = hasCol;

    if (s.gr && anc) {
      const isAria = (plan.fl & FLAG_ARIA_GRID) !== 0;
      const tc = max(1, seed?.grid ? seed.grid[2] : tCols(s));
      const c0 = seed?.grid ? seed.grid[0] : 0, c1 = c0 + (seed?.grid ? seed.grid[1] : tc);
      const sIdx = seed?.start ?? s.ds, r0 = floor(sIdx / tc);
      const av = s.sp ? min(items.length, max(0, s.tt - sIdx)) : max(0, s.tt - sIdx), sEnd = sIdx + av;
      let fs: Element | null = null, fe: Element | null = null;
      const fm: Comment[] = [];
      for (let cur = anc.nextSibling; cur && cur !== endM; cur = cur.nextSibling) {
        if (cur.nodeType === 1) {
          const ce = cur as HTMLElement, sp = ce.getAttribute('data-wv-spacer');
          if (sp === 'grid-start' || sp === 'start') fs = ce;
          else if (sp === 'grid-end' || sp === 'end') fe = ce;
          else if (isAria) {
            const rv = ce.getAttribute('data-wv-row');
            if (rv !== null) {
              const r = Number(rv); s.gw.set(r, ce);
              const rm: Comment[] = [];
              for (let ch = ce.firstChild; ch; ch = ch.nextSibling) if (ch.nodeType === 8 && (ch as Comment).data === 'wi') rm.push(ch as Comment);
              const rc0 = max(r * tc + c0, sIdx);
              for (let k = 0; k < rm.length; k++) {
                const g = rc0 + k, row = hydrateRow(s, ce, g, rm[k], k + 1 < rm.length ? rm[k + 1] : null, hasCol);
                if (row) s.rm.set(g, row);
                stale.push(rm[k]);
              }
              styleAriaRow(ce, r, c0, c1, s.cs, s.rs, plan.sr === 0, c0 * s.cs, EMPTY as readonly number[]);
            }
          }
        } else if (!isAria && cur.nodeType === 8 && (cur as Comment).data === 'wi') fm.push(cur as Comment);
      }
      if (!isAria && fm.length) {
        let m = 0; const tr = ceil(s.tt / tc);
        for (let r = r0; r < tr && m < fm.length; r++) {
          const rc0 = max(r * tc + c0, sIdx), rc1 = min(r * tc + c1, sEnd);
          for (let g = rc0; g < rc1 && m < fm.length; g++, m++) {
            const row = hydrateRow(s, el, g, fm[m], m + 1 < fm.length ? fm[m + 1] : (fe ?? endM), hasCol);
            if (row) s.rm.set(g, row);
            stale.push(fm[m]);
          }
        }
      }
      if (fs) s.ss = fs; else _mv(el, s.ss, anc.nextSibling);
      if (fe) s.es = fe; else _mv(el, s.es, endM && endM.parentNode === el ? endM : null);
      const tr = ceil(s.tt / tc), rr = isAria ? s.gw.size : (av > 0 ? min(tr - r0, ceil((sEnd - r0 * tc) / tc)) : 0);
      s.lw = { r0, r1: min(tr, r0 + rr), c0, c1: min(tc, c1), tr, tc, is: c0 * s.cs, ie: max(0, (tc - c1) * s.cs) };
      applyGridBox(s, s.lw, false, false);
    } else {
      let fe: Element | null = null, s0: Comment | null = null, s1: Comment | null = null;
      for (let x = anc?.nextSibling ?? null; x && x !== endM; x = x.nextSibling) {
        if (x.nodeType === 1) {
          const sp = (x as Element).getAttribute('data-wv-spacer');
          if (sp?.endsWith('start')) s.ss = x as Element;
          else if (sp?.endsWith('end')) s.es = fe = x as Element;
          else if (sp === 'gap') s.gs.push(x as Element);
        } else if (x.nodeType === 8) {
          const d = (x as Comment).data;
          if (d === 'wvs') s0 = x as Comment; else if (d === '/wvs') s1 = x as Comment;
        }
      }
      if (s0 && s1 && seed?.stickyIndex !== undefined) { s.st = hydrateRow(s, el, seed.stickyIndex, s0, s1, hasCol); stale.push(s0, s1); }
      const im = marker?.items ?? (EMPTY as unknown as Comment[]), st0 = seed?.start ?? s.ds;
      for (let j = 0; j < im.length; j++) {
        const g = st0 + j, row = hydrateRow(s, el, g, im[j], im[j + 1] ?? fe ?? endM, hasCol);
        if (row) s.rm.set(g, row);
        stale.push(im[j]);
      }
      s.ws = st0; s.we = st0 + im.length;
    }

    syncRs(s);
    afterHydrateRoot(() => {
      if (s.di) return;
      rep.ve = s.es;
      if (s.st && !s.st.n) s.st.n = firstEl(rep, s.st.e);
      const isAria = s.gr && (plan.fl & FLAG_ARIA_GRID) !== 0, tc = s.gr ? tCols(s) : 1;
      for (const r of s.rm.values()) {
        if (!r.n) r.n = firstEl(rep, r.e);
        if (isAria) { if (r.n && (s.am & 4) === 0) setAttr(r.n, ARIA_ATTRS[2], String((r.i % tc) + 1)); }
        else rowAria(s, r, r.i);
      }
      attach(s);
      const act = activeEl(s.d);
      for (const r of s.rm.values()) {
        if (!r.n) continue;
        const f = hasDesc(r.n, act), p = hasPop(r.n);
        if (f || p) acquireLease(s, r.k, r.i, f, false, p);
      }
      if (s.pi && relTop(s) > 2) s.pi = false;
      if (hasCol || s.sp) {
        reconcileVp(s, true, false, s.pi ? maxP(s) : undefined);
        if (s.pi) toBottom(s);
      }
    });
    return true;
  },

  sync(host: AotHost, rep: AotRepeat, items: readonly unknown[], full?: boolean): void {
    const plan = rep.vp;
    if (!plan) return;
    const st = rep.vh as VState | undefined;
    if (st) { syncData(st, items, full); return; }
    const c = rep.c;
    if (!c || c.nodeType !== 1 || !c.isConnected) {
      const q = pendingMounts.has(rep);
      pendingMounts.set(rep, { h: host, it: items, fl: !!full });
      if (!q) {
        queueMicrotask(() => {
          const p = pendingMounts.get(rep);
          if (!p) return;
          pendingMounts.delete(rep);
          if (rep.vh || !rep.c || rep.c.nodeType !== 1 || !p.h.isConnected) return;
          const s = mkState(p.h, rep, plan, rep.c as HTMLElement, p.it);
          rep.vh = s; rep.ve = s.es; syncData(s, p.it, p.fl);
        });
      }
      return;
    }
    const s = mkState(host, rep, plan, c as HTMLElement, items);
    rep.vh = s; rep.ve = s.es; syncData(s, items, full);
  },

  dispose(_host: AotHost, rep: AotRepeat, remove: boolean | 2): void {
    pendingMounts.delete(rep);
    const st = rep.vh as VState | undefined;
    if (st) disposeState(st, remove);
  },

  scrollToIndex(host: AotHost, index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    const s = pickState(host, options?.target);
    return s ? scrollIdx(s, index, options) : Promise.resolve(false);
  },

  scrollToKey(host: AotHost, key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    const s = pickState(host, options?.target);
    if (!s || s.di) return Promise.resolve(false);
    for (const r of s.rm.values()) if (r.k === key) return scrollIdx(s, r.i, options);
    const g = findKey(s, key);
    return g >= 0 ? scrollIdx(s, g, options) : Promise.resolve(false);
  },

  onConnect(host: AotHost): void {
    hostStates.get(host)?.forEach((s) => {
      if (s.su && !s.di) {
        s.su = false; attach(s);
        reconcileVp(s, true);
        if (s.sv > 0) {
          writeTop(s, s.sv);
          if (relTop(s) > 0) { s.lt = relTop(s); s.sv = 0; reconcileVp(s, true); }
        }
      }
    });
  },

  onDisconnect(host: AotHost): void {
    hostStates.get(host)?.forEach((s) => {
      if (!s.su && !s.di) { s.su = true; s.sv = logTopOf(s, relTop(s) || s.lt || s.pv); detach(s); }
    });
  },
});