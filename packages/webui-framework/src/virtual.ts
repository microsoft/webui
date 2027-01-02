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
const enum K {
  RAIL_LOW = 1_000_000,
  RAIL_HIGH = 7_000_000,
  RAIL_MID = 4_000_000,
  MAX_LEASES = 8,
  REST_OV = 2,
  MAX_VEL_OV = 16,
  MAX_OV = 64,
  FLAG_FLAT = 1,
  FLAG_ARIA_GRID = 8,
  MODE_MEASURED = 1,
  MODE_GRID = 2,
  ANCHOR_END = 1,
  CK_LIST = 1,
  CK_TBODY = 2,
  // User-input recency window (ms) that suppresses bottom-clamp detection on the immediate scroll frame.
  INPUT_MS = 200,
}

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
const G = globalThis;
const isFin = Number.isFinite;
const nowMs = Date.now;
const PASSIVE = { passive: true } as const;
const PASSIVE_CAP = { passive: true, capture: true } as const;
const BOX = { box: 'border-box' as const };
const ROOT_EVS = ['scroll', 'scrollend', 'wheel', 'keydown', 'pointerdown', 'touchstart'] as const;
const NOOP = (): void => {};
const asc = (a: number, b: number): number => a - b;
const cl = (v: number, hi: number): number => (v <= 0 ? 0 : v >= hi ? hi : v);
const EL_EVS = ['focusin', 'focusout', 'compositionstart', 'compositionend', 'toggle'] as const;
const ARIA_ATTRS = ['aria-setsize', 'aria-posinset', 'aria-colindex', 'aria-rowindex', 'aria-rowcount', 'aria-colcount'] as const;
const SP_ATTR = 'data-wv-spacer';
const POS_ROLES = new Set(['option', 'listitem', 'article']);
const C_PROPS = [
  'paddingInlineStart', 'paddingInlineEnd', 'display', 'gridTemplateColumns', 'gridTemplateRows',
  'inlineSize', 'blockSize', 'marginInlineStart', 'gridRowStart', 'gridColumnStart',
] as const;
const enum CP {
  PIS = 0, PIE = 1, DSP = 2, GTC = 3, GTR = 4, SAVED = 5,
  IS = 5, BS = 6, MIS = 7, GRS = 8, GCS = 9,
}
const B_PROPS = ['paddingTop', 'paddingBottom', 'borderTopWidth', 'borderBottomWidth'] as const;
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
const pendingMounts = new WeakMap<AotRepeat, { it: readonly unknown[]; fl: boolean }>();
const hookedProtos = new WeakSet<object>();
const docObservers = new WeakMap<Document, DocObs>();

const rAF: (fn: FrameRequestCallback) => number = G.requestAnimationFrame
  ?? ((fn) => setTimeout(() => fn(nowMs()), 0) as unknown as number);
const cAF: (id: number) => void = G.cancelAnimationFrame ?? clearTimeout;

// ── Cross-Shadow DOM, CSS, Spacer & ARIA Helpers ────────────────────

function mkEl(doc: Document, tag: string, attrs: readonly string[]): HTMLElement {
  const el = doc.createElement(tag);
  for (let i = 0; i < attrs.length; i += 2) el.setAttribute(attrs[i], attrs[i + 1]);
  return el;
}

function ensureCss(node: Node): void {
  const doc = node.ownerDocument;
  if (!doc) return;
  const root = node.getRootNode(), isDoc = root.nodeType === 9;
  if ((!isDoc && !(root.nodeType === 11 && (root as ShadowRoot).host)) || styledRoots.has(root)) return;
  styledRoots.add(root);
  const rk = 'data-webui-resource', rv = 'webui-virtual-ssr', sel = `style[${rk}="${rv}"]`;
  if ((root as ParentNode).querySelector(isDoc ? `style[data-webui-render-policy],${sel}` : sel)) return;
  if (!isDoc && G.CSSStyleSheet && 'adoptedStyleSheets' in root) {
    try {
      let sh = sharedSheets.get(doc);
      if (!sh) { sh = new G.CSSStyleSheet(); sh.replaceSync(VIRTUAL_BASE_CSS); sharedSheets.set(doc, sh); }
      const sr = root as ShadowRoot;
      if (!sr.adoptedStyleSheets.includes(sh)) sr.adoptedStyleSheets = [...sr.adoptedStyleSheets, sh];
      return;
    } catch { /* fallback */ }
  }
  const t = isDoc ? (doc.head ?? doc.documentElement) : (root as ParentNode);
  if (!t) return;
  const st = mkEl(doc, 'style', [rk, rv, 'data-webui-strategy', 'style']), nonce = resolveCspNonce(doc);
  if (nonce) st.setAttribute('nonce', nonce);
  st.textContent = VIRTUAL_BASE_CSS;
  t.appendChild(st);
}

function mkSpacer(doc: Document, p: VirtualPlanV1, tok: string): HTMLElement {
  const el = mkEl(doc, p.ck === K.CK_LIST ? 'li' : p.ck === K.CK_TBODY ? 'tr' : 'div', ['aria-hidden', 'true', 'role', 'presentation', SP_ATTR, tok]);
  if (p.ck === K.CK_TBODY) el.appendChild(mkEl(doc, 'td', ['colspan', String(max(1, p.tc ?? 1))]));
  return el;
}

function setSpacer(s: VState, sp: Element, px: number): void {
  const t = (s.p.ck === K.CK_TBODY ? sp.firstElementChild : sp) as HTMLElement | null;
  if (!t) return;
  setCss(t, CP.BS, `${px > 0 ? round(px * 100) / 100 : 0}px`);
  sp.removeAttribute('data-wv-s');
}

function setAttr(el: Element, k: string, v: string): void {
  if (el.getAttribute(k) !== v) el.setAttribute(k, v);
}

function setCss(el: HTMLElement, p: number, v: string): void {
  const k = C_PROPS[p];
  if (el.style[k] !== v) el.style[k] = v;
}

function toInt(v: unknown, fb: number): number {
  const n = typeof v === 'number' || (typeof v === 'string' && v.trim()) ? Number(v) : -1;
  return isFin(n) && n >= 0 ? floor(n) : fb;
}

function readPath(h: AotHost, path: string, sc?: AotScope): unknown {
  const d = path.indexOf('.'), b = _rs(h, sc, d < 0 ? path : path.slice(0, d));
  return d < 0 ? b : dotWalk(b, path, d + 1);
}

function keyOf(rep: AotRepeat, item: unknown, fb: number): AotKey {
  if (rep.k) {
    try {
      const k = rep.k(item);
      if (typeof k === 'string' || isFin(k)) return k as AotKey;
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

function rmRow(s: VState, e: AotLeafRow | AotView): void { removeEntry(s.h, s.rep, e); }

function moveAfter(s: VState, cur: Node | null, c: ParentNode & Node, e: AotLeafRow | AotView): Node | null {
  const ref = cur ? cur.nextSibling : c.firstChild;
  if (s.rep.f === 0) { const n = (e as AotLeafRow).n; _mv(c, n, ref); return n; }
  const v = e as AotView;
  insertViewBefore(s.h, ref, c, v);
  return lastViewNode(v) ?? cur;
}

function ariaMask(rep: AotRepeat, items: readonly unknown[]): number {
  const key = rep.b as object, hit = authoredAriaCache.get(key);
  if (hit !== undefined) return hit;
  let m = 0;
  if (rep.f === 0) {
    try {
      const el = rep.b.m(items.length ? items[0] : {}).n;
      for (let i = 0; i < 4; i++) if (el.hasAttribute(ARIA_ATTRS[i])) m |= 1 << i;
      if (items.length) authoredAriaCache.set(key, m);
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
      const tag = h.slice(i, j).toLowerCase(), sep = (c: number): boolean => !(c > 32) || c === 47;
      for (let k = 0; k < 4; k++) {
        const a = ARIA_ATTRS[k];
        for (let p = tag.indexOf(a); p > 0; p = tag.indexOf(a, p + 1)) {
          const nc = tag.charCodeAt(p + a.length);
          if (sep(tag.charCodeAt(p - 1)) && (sep(nc) || nc === 61)) { m |= 1 << k; break; }
        }
      }
    }
  }
  authoredAriaCache.set(key, m);
  return m;
}

function setRowAria(s: VState, el: Element | null, g: number): void {
  if (!el || s.tt <= 0) return;
  const role = el.getAttribute('role');
  if (role === 'treeitem') return;
  if (s.th >= 0 || el.localName === 'tr' || role === 'row') {
    if (!(s.am & 8)) setAttr(el, ARIA_ATTRS[3], String(max(0, s.th) + g + 1));
    return;
  }
  if ((s.am & 3) === 3 || (s.p.ck !== K.CK_LIST && (!role || !POS_ROLES.has(role)))) return;
  if (!(s.am & 1)) setAttr(el, ARIA_ATTRS[0], String(s.tt));
  if (!(s.am & 2)) setAttr(el, ARIA_ATTRS[1], String(g + 1));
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

function railJump(s: VState, target: number, tot: number, keep?: boolean): number {
  const rl = s.rl, h = max(1, s.vh), lv = cl(target, max(0, tot - h));
  if (tot <= SAFE_NATIVE_EXTENT_PX) { rl.o = 0; rl.rb = false; return (rl.lp = lv); }
  const maxP = max(1, SAFE_NATIVE_EXTENT_PX - h), maxO = max(0, tot - SAFE_NATIVE_EXTENT_PX);
  const ko = keep ? cl(rl.o, maxO) : -1, kp = lv - ko;
  const no = keep && kp >= 0 && kp <= maxP && (rl.td || ((kp >= K.RAIL_LOW || !ko) && (kp <= K.RAIL_HIGH || ko + SAFE_NATIVE_EXTENT_PX >= tot)))
    ? ko : cl(lv - K.RAIL_MID, maxO);
  rl.rb = no !== rl.o;
  rl.o = no;
  return (rl.lp = cl(lv - no, maxP));
}

// ── Measured 1D (Fenwick + Sparse + Shared ResizeObserver) ──────────

interface ObsInfo { s: VState; i: number; }
interface DocObs { ro: ResizeObserver; e: WeakMap<Element, ObsInfo>; }
interface Measured {
  sp: boolean; est: number;
  b: Float64Array | null; n: number; hi: number;
  ix: number[]; dl: number[]; sd: number;
  doc: Document | null; obs: Set<Element>;
}

function bitPt(b: Float64Array, i: number): number {
  const p = i + 1; let s = b[p]; const stop = p - (p & -p);
  for (let z = p - 1; z !== stop; z -= z & -z) s -= b[z];
  return s;
}

function bitAdd(b: Float64Array, n: number, i: number, d: number): void {
  if (!d) return;
  for (let j = i + 1; j <= n; j += j & -j) b[j] += d;
}

function bitPre(b: Float64Array, end: number): number {
  let i = end, s = 0;
  while (i > 0) { s += b[i]; i -= i & -i; }
  return s;
}

function spLb(ix: number[], t: number): number {
  let lo = 0, hi = ix.length;
  while (lo < hi) { const m = (lo + hi) >>> 1; if (ix[m] < t) lo = m + 1; else hi = m; }
  return lo;
}

function mReset(s: VState, prev?: readonly unknown[], next?: readonly unknown[]): void {
  const m = s.me!, sp = s.sp;
  m.sp = sp; m.est = s.rs;
  const nn = max(0, s.tt), pb = m.b, pn = m.n;
  if (!prev || sp) mUnobs(m);
  m.n = nn; m.ix.length = m.dl.length = m.sd = m.hi = 0;
  if (sp) { m.b = null; return; }
  const nb = new Float64Array(nn + 1);
  let p = 1; while (p <= nn >>> 1) p <<= 1;
  m.b = nb; m.hi = nn ? p : 0;
  if (pb && pn > 0 && nn > 0 && prev && next) {
    const pl = min(pn, prev.length), nl = min(nn, next.length), ml = min(pl, nl), sh = nl - pl;
    let pf = 0; while (pf < ml && prev[pf] === next[pf]) pf++;
    let sm = pf < ml && sh > 0;
    if (sm) for (let i = 0; i < pl; i++) if (prev[i] !== next[i + sh]) { sm = false; break; }
    if (pf === ml || sm) {
      for (let i = 0, lim = sm ? pl : pf, o = sm ? sh : 0; i < lim; i++) bitAdd(nb, nn, i + o, bitPt(pb, i));
    } else {
      const map = new Map<AotKey, number>();
      for (let i = 0; i < pl; i++) { const d = bitPt(pb, i); if (d) map.set(keyOf(s.rep, prev[i], i), d); }
      if (map.size) for (let i = 0; i < nl; i++) bitAdd(nb, nn, i, map.get(keyOf(s.rep, next[i], i)) ?? 0);
    }
  }
}

function mSet(m: Measured, i: number, h: number): number {
  if (i < 0 || i >= m.n || !isFin(h) || h < 0) return 0;
  const nd = h - m.est;
  if (m.b) {
    const diff = nd - bitPt(m.b, i);
    if (abs(diff) < 0.01) return 0;
    bitAdd(m.b, m.n, i, diff);
    return diff;
  }
  const pos = spLb(m.ix, i), ex = pos < m.ix.length && m.ix[pos] === i, diff = ex ? nd - m.dl[pos] : nd;
  if (abs(diff) < 0.01) return 0;
  if (ex) m.dl[pos] = nd; else { m.ix.splice(pos, 0, i); m.dl.splice(pos, 0, nd); }
  m.sd += diff;
  return diff;
}

function mObs(s: VState): void {
  const RO = G.ResizeObserver, m = s.me!;
  if (!RO) return;
  let sh = docObservers.get(s.d);
  if (!sh) {
    const e = new WeakMap<Element, ObsInfo>(), pend = new Map<VState, number>();
    const ro = new RO((list) => {
      for (let i = 0; i < list.length; i++) {
        const en = list[i], info = e.get(en.target);
        if (!info || !en.target.isConnected) continue;
        const st = info.s, mm = st.me;
        if (!mm || st.di || st.su) continue;
        const h = en.borderBoxSize?.[0]?.blockSize ?? en.contentRect.height ?? -1;
        if (h < 0 || !isFin(h)) continue;
        if (h === 0) { const p = en.target.parentElement; if (p && !p.clientWidth && !p.clientHeight) continue; }
        const diff = mSet(mm, info.i, h);
        if (!diff) continue;
        pend.set(st, (pend.get(st) ?? 0) + (info.i < st.ai ? diff : 0));
      }
      if (pend.size) {
        const bs = [...pend];
        pend.clear();
        for (const [st, da] of bs) {
          if (st.di || st.su) continue;
          const own = chkOwn(st);
          if (st.pi) { const cur = relTop(st); if (cur < st.lt - 2 && cur < domMax(st) - 2) st.pi = false; }
          if (own && !st.pi && !st.sc) shiftScroll(st, da);
          st.cl = 0;
          reconcileVp(st, true);
          if (st.pi) jumpTop(st);
        }
      }
    });
    docObservers.set(s.d, sh = { ro, e });
  }
  m.doc = s.d;
  const nx = new Set<Element>();
  for (const r of s.rm.values()) {
    if (!r.n) continue;
    nx.add(r.n);
    const prev = sh.e.get(r.n);
    if (!prev || prev.i !== r.i || prev.s !== s) { if (prev) sh.ro.unobserve(r.n); sh.e.set(r.n, { s, i: r.i }); sh.ro.observe(r.n, BOX); }
  }
  for (const old of m.obs) if (!nx.has(old) && sh.e.delete(old)) sh.ro.unobserve(old);
  m.obs = nx;
}

function mUnobs(m: Measured): void {
  const sh = m.doc ? docObservers.get(m.doc) : undefined;
  if (sh) for (const el of m.obs) if (sh.e.delete(el)) sh.ro.unobserve(el);
  m.obs.clear();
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
  ak?: AotKey; ai: number; pi: boolean; pf: number;
  cl: number; ui: number;
  oy: number; ox: number; lt: number; lx: number; ts: number; vl: number;
  lk: string; rf: number; su?: boolean; di?: boolean;
  so?: ResizeObserver | null; io?: IntersectionObserver | null; mo?: MutationObserver | null;
  sw?: { i: number; r: (ok: boolean) => void } | null;
  rw?: (() => void) | null;
  rp?: Promise<void> | null;
  sc?: ((ok: boolean) => void) | null; sa?: boolean;
  sj: number; sv: number; pv: number; sb: number; si: number;
}
// ── Viewport, Origin, Scroll & 2D Grid ──────────────────────────────

function isWin(r: HTMLElement | Window): r is Window { return typeof (r as Window).scrollY === 'number'; }
function scEl(s: VState, r: HTMLElement | Window): HTMLElement { return isWin(r) ? s.d.documentElement : r; }

function initPitch(s: VState): void {
  const { vh, vw, p } = s;
  const u = (v: number, k: string | undefined): number => !k ? v : UNIT_PX[k] ? v * UNIT_PX[k]
    : (v * (k === 'vmin' ? min(vh, vw) : k === 'vmax' ? max(vh, vw) : k.endsWith('vh') || k === 'vb' ? vh : k.endsWith('vw') || k === 'vi' ? vw : 1000)) / 100;
  s.rs = max(1, u(p.rs, p.ru));
  s.cs = max(1, u(p.cs ?? p.rs, p.cu ?? p.ru));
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

function gcs(s: VState, el: Element): CSSStyleDeclaration | undefined { return s.d.defaultView?.getComputedStyle?.(el); }

function refreshVp(s: VState): void {
  const de = s.d.documentElement, win = s.d.defaultView, r = s.sr;
  s.rt = gcs(s, s.el)?.direction === 'rtl';
  const wh = win?.innerHeight || de.clientHeight || 600, ww = win?.innerWidth || de.clientWidth || 800;
  if (!r || isWin(r)) { s.rh = 0; s.vh = wh; s.vw = ww; return; }
  const ch = r.clientHeight, cw = r.clientWidth;
  s.rh = ch;
  s.vh = !ch || (ch > wh && r.scrollHeight <= ch + 2) ? wh : ch;
  s.vw = !cw || (cw > ww && r.scrollWidth <= cw + 2) ? ww : cw;
}

function refreshOrig(s: VState, entry?: IntersectionObserverEntry): boolean {
  const r = s.sr, poy = s.oy, pox = s.ox;
  if (!r || r === s.el) { s.oy = s.ox = 0; return false; }
  let top = 0, left = 0, right = s.vw;
  if (!isWin(r)) {
    const rr = entry ? entry.rootBounds : r.getBoundingClientRect();
    if (!rr) return false;
    top = rr.top + (entry ? max(0, rr.height - (s.rh || s.vh)) / 2 : r.clientTop);
    left = rr.left + (entry ? 0 : r.clientLeft);
    right = entry ? rr.right : left + r.clientWidth;
  }
  const cr = entry ? entry.boundingClientRect : s.el.getBoundingClientRect();
  const sx = sPos(r, true), sy = sPos(r);
  s.oy = max(0, cr.top - top + sy);
  s.ox = s.rt ? max(0, right - cr.right - sx) : max(0, cr.left - left + sx);
  const cy = abs(s.oy - poy) > 0.5;
  if (cy && s.sa && !s.sc && abs(sy - (poy + s.lt)) <= 1.5) writeTop(s, s.lt);
  return cy || abs(s.ox - pox) > 0.5;
}

function tCols(s: VState): number {
  const cp = s.p.cp;
  return typeof cp === 'number' && cp > 0 ? cp : typeof cp === 'string' ? max(1, toInt(readPath(s.h, cp, s.rep.s), 1)) : 1;
}
function offOf(s: VState, i: number): number {
  const m = s.me;
  if (!m) return i * s.rs;
  if (i <= 0) return 0;
  const c = i > m.n ? m.n : i;
  if (m.b) return c * m.est + bitPre(m.b, c);
  let d = 0;
  for (let k = 0; k < m.ix.length && m.ix[k] < c; k++) d += m.dl[k];
  return c * m.est + d;
}
function szOf(s: VState, i: number): number {
  const m = s.me;
  if (!m) return s.rs;
  if (i < 0 || i >= m.n) return m.est;
  const p = m.b ? -1 : spLb(m.ix, i);
  return max(0, m.est + (m.b ? bitPt(m.b, i) : p < m.ix.length && m.ix[p] === i ? m.dl[p] : 0));
}
function totPx(s: VState): number {
  const m = s.me;
  return s.gr ? ceil(s.tt / tCols(s)) * s.rs : m ? m.n * m.est + (m.b ? bitPre(m.b, m.n) : m.sd) : s.tt * s.rs;
}
function idxAt(s: VState, y: number): number {
  if (s.tt <= 0 || y <= 0) return 0;
  const m = s.me;
  if (!m) return min(s.tt - 1, floor(y / s.rs));
  if (!m.n) return 0;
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
    if (y < ob) break;
    if (y < ob + max(0, est + m.dl[i])) return di;
    cd += m.dl[i]; prev = di + 1;
  }
  return min(m.n - 1, prev + floor(max(0, y - prev * est - cd) / est));
}
function actRail(s: VState, tot = totPx(s)): Rail | null { return tot > SAFE_NATIVE_EXTENT_PX ? s.rl : null; }
function logTopOf(s: VState, phys = relTop(s)): number { const rl = actRail(s); return rl ? rl.o + phys : phys; }
function maxP(s: VState, tot = totPx(s)): number { return max(0, min(tot, SAFE_NATIVE_EXTENT_PX) - s.vh); }

function domMax(s: VState): number {
  const r = s.sr;
  if (!r) return 0;
  const e = scEl(s, r);
  return max(0, e.scrollHeight - (isWin(r) ? (e.clientHeight || s.vh) : (s.rh || s.vh)) - s.oy);
}

function writeTop(s: VState, val: number, beh: ScrollBehavior = 'instant', left?: number): boolean {
  const r = s.sr;
  if (!r) return false;
  const top = max(0, s.oy + val), lx = left !== undefined ? (s.rt ? -1 : 1) * max(0, s.ox + left) : undefined;
  const canTo = typeof r.scrollTo === 'function';
  const smooth = (beh === 'smooth' && canTo) || (beh === 'auto' && gcs(s, scEl(s, r))?.scrollBehavior === 'smooth');
  if (!smooth) {
    cAF(s.pf); s.lt = val; s.cl = 0;
    if (left !== undefined) s.lx = s.rt ? -left : left;
    s.pf = rAF(() => { s.pf = 0; });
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
  let t = base > 0 || s.p.an === K.ANCHOR_END ? max(0, base + d) : base;
  if (rec) { reconcileVp(s, true, true, t); t = s.lt; }
  if (dm >= 0 && t >= dm - 0.5) return;
  if (t !== c) writeTop(s, t);
}

function jumpTop(s: VState, tgt?: number, tot = totPx(s)): void {
  const t = tgt ?? tot;
  writeTop(s, actRail(s, tot) ? railJump(s, t, tot) : cl(t, max(0, tot - s.vh)));
}

function cancelJump(s: VState): void {
  s.sj++;
  s.sa = false;
  s.sc?.(false);
  if (s.sw) { const w = s.sw; s.sw = null; w.r(false); }
  s.rw?.();
}

function isClamp(s: VState, cur: number): boolean { return cur < max(s.lt, s.cl) && cur >= domMax(s) - 1.5; }

function chkOwn(s: VState, cur?: number): boolean {
  if (s.sa && !s.sc) {
    const c = cur ?? relTop(s);
    if (abs(c - s.lt) > 1.5 && !isClamp(s, c)) { cancelJump(s); return false; }
  }
  return true;
}

function applyGridBox(s: VState, w: GridWin, lead: boolean, trail: boolean): void {
  const el = s.el, self = s.p.sr === 0, cols = max(1, w.c1 - w.c0);
  let sn = savedContainers.get(el);
  if (!sn) {
    const arr = new Array<string>(CP.SAVED);
    for (let i = 0; i < CP.SAVED; i++) arr[i] = el.style[C_PROPS[i]];
    savedContainers.set(el, sn = { s: arr });
  }
  setCss(el, CP.PIS, self ? '' : `${w.is}px`);
  setCss(el, CP.PIE, self ? '' : `${w.ie}px`);
  setCss(s.ss as HTMLElement, CP.IS, `${max(0, w.tc * s.cs - (self ? 0 : w.is))}px`);
  if (s.p.fl & K.FLAG_ARIA_GRID) {
    if (!(s.ac & 1)) { sn.ar = true; setAttr(el, ARIA_ATTRS[4], String(w.tr)); }
    if (!(s.ac & 2)) { sn.ac = true; setAttr(el, ARIA_ATTRS[5], String(w.tc)); }
  } else {
    setCss(el, CP.DSP, 'grid');
    let tpl = `repeat(${cols}, ${s.cs}px)`;
    if (self && (w.is > 0 || lead)) tpl = `${w.is}px ${tpl}`;
    if (self && (w.ie > 0 || trail)) tpl = `${tpl} ${w.ie}px`;
    setCss(el, CP.GTC, tpl);
  }
}

function styleAriaRow(s: VState, el: HTMLElement, r: number, c0: number, c1: number, off: readonly number[]): number {
  const { cs, rs } = s, self = s.p.sr === 0;
  setAttr(el, ARIA_ATTRS[3], String(r + 1));
  setCss(el, CP.DSP, 'grid');
  setCss(el, CP.BS, `${rs}px`);
  let mn = c0, mx = c1 - 1;
  for (let i = 0; i < off.length; i++) { if (off[i] < mn) mn = off[i]; if (off[i] > mx) mx = off[i]; }
  const span = max(1, mx - mn + 1);
  setCss(el, CP.GTC, `repeat(${span}, ${cs}px)`);
  setCss(el, CP.IS, `${span * cs}px`);
  setCss(el, CP.MIS, `${(off.length ? (self ? mn : mn - c0) : (self ? c0 : 0)) * cs}px`);
  return mn;
}

function colAria(s: VState, n: Element | null, c: number): void {
  if (n && !(s.am & 4)) setAttr(n, ARIA_ATTRS[2], String(c + 1));
}

function reconcileGrid(s: VState, tc: number, w: GridWin, dc: boolean, full?: boolean): [number, number] {
  const { el, rm, gw, le, gs, rs, cs } = s;
  const isAria = (s.p.fl & K.FLAG_ARIA_GRID) !== 0, self = s.p.sr === 0;
  let byK: Map<AotKey, Row> | null = null;
  if (dc && rm.size) { byK = new Map(); for (const r of rm.values()) byK.set(r.k, r); rm.clear(); }

  const inW = (idx: number): boolean => {
    const r = floor(idx / tc), c = idx % tc;
    return r >= w.r0 && r < w.r1 && c >= w.c0 && c < w.c1 && hasItem(s, idx);
  };
  const lc = new Map<number, Row>();
  if (!byK) {
    for (const [idx, r] of rm) if (!inW(idx)) {
      if (le.has(r.k)) lc.set(idx, r); else { rmRow(s, r.e); rm.delete(idx); }
    }
  }

  const ensure = (g: number, c: number, par: HTMLElement): Row | null => {
    if (!hasItem(s, g)) return null;
    const val = itemAt(s, g), k = keyOf(s.rep, val, g);
    let r = byK ? byK.get(k) : rm.get(g);
    if (r) {
      if (byK) { byK.delete(k); r.i = g; r.k = k; rebind(s, r.e, val, full); r.n = firstEl(s.rep, r.e); rm.set(g, r); }
    } else {
      const e = createEntry(s.h, s.rep, val, par);
      rm.set(g, r = { i: g, k, e, n: firstEl(s.rep, e) });
    }
    return r;
  };

  if (byK) for (const [k, r] of byK) if (le.has(k)) {
    const ng = findKey(s, k);
    const idx = ng >= 0 && ng < s.tt ? (rebind(s, r.e, itemAt(s, ng), full), r.i = ng, inW(ng) ? -1 : ng) : (s.sp && r.i < s.tt ? r.i : -1);
    if (idx >= 0) { byK.delete(k); rm.set(idx, r); lc.set(idx, r); }
  }

  const lCols = new Map<number, number[]>();
  let lead = false, trail = false;
  for (const idx of lc.keys()) {
    const r = floor(idx / tc), c = idx % tc;
    if (c < w.c0) lead = true; else if (c >= w.c1) trail = true;
    let arr = lCols.get(r); if (!arr) lCols.set(r, arr = []); arr.push(c);
  }
  const rows: number[] = [];
  for (const [r, arr] of lCols) {
    if (arr.length > 1) arr.sort(asc);
    if (r < w.r0 || r >= w.r1) rows.push(r);
  }
  for (let r = w.r0; r < w.r1; r++) rows.push(r);
  rows.sort(asc);
  const fRow = rows[0] ?? w.r0, lEnd = rows.length ? rows[rows.length - 1] + 1 : w.r1;

  applyGridBox(s, w, lead, trail);
  _mv(el, s.ss, s.rep.a ? s.rep.a.nextSibling : el.firstChild);
  let cur: Node | null = s.ss, gu = 0;
  const visit = (r: number, off: readonly number[], par: HTMLElement, fn: (c: number, cell: Row) => void): void => {
    let i = 0;
    for (; i < off.length && off[i] < w.c0; i++) { const x = lc.get(r * tc + off[i]); if (x) fn(off[i], x); }
    if (r >= w.r0 && r < w.r1) for (let c = w.c0; c < w.c1; c++) { const idx = r * tc + c; if (idx >= s.tt) break; const x = ensure(idx, c, par); if (x) fn(c, x); }
    for (; i < off.length; i++) { const x = lc.get(r * tc + off[i]); if (x) fn(off[i], x); }
  };

  const cSpan = max(1, w.c1 - w.c0), base = self && (w.is > 0 || lead) ? 2 : 1, tracks = ['auto'];
  if (isAria) for (const [ri, rw] of gw) if ((ri < w.r0 || ri >= w.r1) && !lCols.has(ri)) { rw.remove(); gw.delete(ri); }
  let ti = 1;
  for (let ri = 0; ri < rows.length; ri++) {
    const b = rows[ri];
    if (ri && b > rows[ri - 1] + 1) {
      const g = gs[gu] ?? (gs[gu] = mkSpacer(s.d, s.p, 'grid-gap')); gu++;
      setSpacer(s, g, (b - rows[ri - 1] - 1) * rs);
      if (!isAria) { tracks.push('auto'); setCss(g as HTMLElement, CP.GRS, String(++ti)); }
      _mv(el, g, cur.nextSibling); cur = g;
    }
    const tn = String(++ti), off = lCols.get(b) ?? (EMPTY as readonly number[]);
    if (isAria) {
      let rw = gw.get(b);
      if (!rw) gw.set(b, rw = mkEl(s.d, 'div', ['role', 'row', 'data-wv-row', String(b)]));
      const mn = styleAriaRow(s, rw, b, w.c0, w.c1, off);
      _mv(el, rw, cur.nextSibling); cur = rw;
      let cc: Node | null = null;
      visit(b, off, rw, (c, cell) => {
        if (cell.n) { colAria(s, cell.n, c); setCss(cell.n as HTMLElement, CP.GCS, String(c - mn + 1)); }
        cc = moveAfter(s, cc, rw!, cell.e);
      });
    } else {
      tracks.push(`${rs}px`);
      visit(b, off, el, (c, cell) => {
        const he = cell.n as HTMLElement | null;
        if (he) {
          setCss(he, CP.GRS, tn);
          const ox = c < w.c0 ? (self ? c * cs : (c - w.c0) * cs) : c >= w.c1 ? (c - w.c1) * cs : 0;
          setCss(he, CP.GCS, String(c < w.c0 ? 1 : c >= w.c1 ? base + cSpan : base + (c - w.c0)));
          setCss(he, CP.MIS, c < w.c0 || ox > 0 ? `${ox}px` : '');
        }
        cur = moveAfter(s, cur, el, cell.e)!;
      });
    }
  }
  if (!isAria) {
    tracks.push('auto');
    setCss(el, CP.GTR, tracks.join(' '));
    setCss(s.ss as HTMLElement, CP.GRS, '1');
    setCss(s.es as HTMLElement, CP.GRS, String(++ti));
  }
  if (byK) for (const r of byK.values()) rmRow(s, r.e);
  while (gs.length > gu) gs.pop()!.remove();
  _mv(el, s.es, cur.nextSibling);
  return [fRow * rs, lEnd * rs];
}
// ── Core Lifecycle, Leases, Sticky & 1D Reconciliation ────────────────

function onEv(this: VState, e: Event): void {
  const s = this, t = e.type, rl = s.rl;
  if (t === 'scroll') schedScroll(s, true);
  else if (t === 'scrollend') s.sc?.(true);
  else if (t === 'resize') { refreshVp(s); refreshOrig(s); schedScroll(s); }
  else if (t === 'wheel' || t === 'keydown' || t === 'touchstart' || t === 'pointerdown') {
    if (t === 'pointerdown') {
      const r = s.sr;
      if (!r) return;
      const x = (e as PointerEvent).clientX, w = isWin(r), l = w ? 0 : r.getBoundingClientRect().left + r.clientLeft;
      if (!(s.rt ? x <= l : x >= l + (w ? s.vw : r.clientWidth))) return;
      rl.td = true; rl.ik = 1;
    } else if (t !== 'touchstart') { rl.ik = 0; rl.td = false; }
    s.cl = 0; s.ui = nowMs();
    if (s.sa) cancelJump(s);
  } else if (t === 'pointerup' || t === 'pointercancel') {
    rl.td = false;
  } else if (t === 'focusout' || t === 'toggle') {
    refreshLeases(s);
  } else if (e.target) {
    for (const r of s.rm.values()) if (r.n && hasDesc(r.n, e.target as Node)) {
      if (t === 'compositionend') { const c = s.le.get(r.k); if (c) { c.c = false; refreshLeases(s); } }
      else { const f = t === 'focusin'; acquireLease(s, r.k, r.i, f, !f, f && hasPop(r.n)); }
      break;
    }
  }
}

function updRow(s: VState, r: Row, g: number, val: unknown, k: AotKey, full?: boolean): void {
  r.i = g; r.k = k;
  rebind(s, r.e, val, full);
  if (s.rep.f === 1) r.n = firstEl(s.rep, r.e);
  setRowAria(s, r.n, g);
}

function restoreSv(s: VState): void {
  if (s.sv <= 0) return;
  if (relTop(s) > 0) { s.sv = 0; return; }
  writeTop(s, s.sv);
  const t = relTop(s);
  if (t > 0) { s.lt = t; s.sv = 0; reconcileVp(s, true); }
}

function resHost(h: AotHost): void {
  hostStates.get(h)?.forEach((s) => {
    if (s.su && !s.di) { s.su = false; attach(s); reconcileVp(s, true); restoreSv(s); }
  });
}

function susHost(h: AotHost): void {
  hostStates.get(h)?.forEach((s) => {
    if (!s.su && !s.di) { s.su = true; s.sv = logTopOf(s, relTop(s) || s.lt || s.pv); detach(s); }
  });
}

function mkState(host: AotHost, rep: AotRepeat, plan: VirtualPlanV1, el: HTMLElement, items: readonly unknown[]): VState {
  const gpo = Object.getPrototypeOf, hp = HTMLElement.prototype;
  let pr: object | null = gpo(host);
  while (pr && pr !== hp && !Object.hasOwn(pr, 'connectedCallback')) pr = gpo(pr);
  if (pr && pr !== hp && !hookedProtos.has(pr)) {
    hookedProtos.add(pr);
    const proto = pr as { connectedCallback(): void; disconnectedCallback(): void };
    const oc = proto.connectedCallback, od = proto.disconnectedCallback;
    proto.connectedCallback = function (this: AotHost): void { oc.call(this); resHost(this); };
    proto.disconnectedCallback = function (this: AotHost): void { susHost(this); od.call(this); };
  }
  const doc = host.ownerDocument, gr = plan.m === K.MODE_GRID, sp = plan.ct !== undefined;
  const s: VState = {
    h: host, d: doc, rep, p: plan, el,
    an: Array.isArray(plan.sr) ? ((rep.vs as HTMLElement | null) ?? null) : null,
    sp, gr, am: ariaMask(rep, items),
    ac: +el.hasAttribute(ARIA_ATTRS[4]) | (+el.hasAttribute(ARIA_ATTRS[5]) << 1),
    th: -1, rs: 1, cs: 1, vh: 600, vw: 800, rh: 0, cw: 0, rt: false, vi: true,
    ss: mkSpacer(doc, plan, `${gr ? 'grid-' : ''}start`),
    es: mkSpacer(doc, plan, `${gr ? 'grid-' : ''}end`),
    gs: [], rm: new Map(), gw: new Map(), le: new Map(),
    me: plan.m === K.MODE_MEASURED ? { sp, est: 1, b: null, n: 0, hi: 0, ix: [], dl: [], sd: 0, doc: null, obs: new Set() } : null,
    rl: { o: 0, lp: 0, ik: 0, td: false, rb: false },
    ws: 0, we: 0, tt: 0, ds: 0, it: EMPTY, ai: -1, pi: plan.an === K.ANCHOR_END, pf: 0, cl: 0, ui: 0,
    oy: 0, ox: 0, lt: 0, lx: 0, ts: 0, vl: 0, lk: '', rf: 0, sj: 0, sv: 0, pv: 0, sb: 0, si: -1,
    handleEvent: onEv,
  };
  initPitch(s);
  if (s.me) mReset(s);
  let set = hostStates.get(host);
  if (!set) hostStates.set(host, set = new Set());
  set.add(s);
  return s;
}

function bindEv(s: VState, r: HTMLElement | Window, on: boolean): void {
  const m = on ? 'addEventListener' : 'removeEventListener', w = s.d.defaultView ?? (G as unknown as Window);
  for (let i = 0; i < ROOT_EVS.length; i++) r[m](ROOT_EVS[i], s, i > 1 ? PASSIVE_CAP : PASSIVE);
  w[m]('pointerup', s, PASSIVE); w[m]('pointercancel', s, PASSIVE);
  if (isWin(r)) r[m]('resize', s, PASSIVE);
  for (let i = 0; i < EL_EVS.length; i++) s.el[m](EL_EVS[i], s, i > 3);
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
  if (!s.an && typeof s.p.sr === 'string') {
    for (let c = parentOf(s.el); c; c = parentOf(c)) if (c.nodeType === 1 && (c as HTMLElement).id === s.p.sr) { s.an = c as HTMLElement; break; }
  }
  if (s.p.ck === K.CK_TBODY && s.th < 0) {
    const tb = s.el.closest('table') as HTMLTableElement | null;
    if (tb) { s.th = tb.tHead?.rows.length ?? 0; s.tb = tb; s.ac |= +tb.hasAttribute(ARIA_ATTRS[4]) << 2; }
  }
  setAttr(s.el, 'data-wv-list', '');
  if (s.tb) setAttr(s.tb, 'data-wv-table', '');
  const r: HTMLElement | Window = s.p.sr === 1 ? (s.d.defaultView ?? (G as unknown as Window)) : (s.an ?? s.el);
  s.sr = r;
  refreshVp(s);
  if (s.p.ru || s.p.cu) {
    initPitch(s);
    if (!s.pr) {
      const p = mkEl(s.d, 'span', ['aria-hidden', 'true', 'role', 'presentation', 'data-wv-probe', '']);
      setCss(p, CP.BS, s.p.ru ? `${s.p.rs * 10}${s.p.ru}` : '0px');
      setCss(p, CP.IS, s.p.cu ? `${(s.p.cs ?? s.p.rs) * 10}${s.p.cu}` : '0px');
      s.pr = p;
    }
    const h = s.p.ck === K.CK_TBODY ? s.ss.firstElementChild : s.ss;
    if (h && s.pr.parentNode !== h) h.appendChild(s.pr);
  }
  refreshOrig(s);
  bindEv(s, r, true);
  const t = isWin(r) ? s.d.body : r, RO = G.ResizeObserver;
  if (RO) {
    s.so = new RO((list) => {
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
      const { vh, vw } = s;
      let ch = false;
      if (res) { refreshVp(s); ch = refreshOrig(s) || s.vh !== vh || s.vw !== vw; if (s.sr === s.el) restoreSv(s); }
      if (inv) { if (s.me) mReset(s); reconcileVp(s, true); }
      else if (ch) schedScroll(s);
    });
    if (t) s.so.observe(t);
    if (s.me && s.el !== t) s.so.observe(s.el, BOX);
    if (s.pr) s.so.observe(s.pr, BOX);
  }
  if (r !== s.el) {
    const MO = G.MutationObserver, IO = G.IntersectionObserver;
    if (MO) {
      s.mo = new MO((recs) => {
        if (s.di || s.su) return;
        for (const rec of recs) for (const n of rec.removedNodes) if (n.nodeType === 1) s.so?.unobserve(n as Element);
        obsPrev(s, r);
        if (refreshOrig(s)) schedScroll(s);
      });
    }
    obsPrev(s, r, s.mo);
    if (IO) {
      s.io = new IO((list) => {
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
  cancelJump(s); cAF(s.pf); s.pf = s.cl = s.ui = 0; s.rp = null; cAF(s.rf); s.rf = 0;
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
    if (s.pf) {
      cAF(s.pf); s.pf = 0;
      if (isClamp(s, relTop(s)) && (!s.gr || abs(relLeft(s) - s.lx) <= 1.5)) return;
    }
    chkOwn(s);
  }
  if (s.io && !s.vi) { s.pd = true; return; }
  if (s.rf) return;
  s.rf = rAF((now) => {
    s.rf = 0;
    if (s.di || s.su) return;
    const cur = relTop(s);
    chkOwn(s, cur);
    if (s.sv > 0 && (cur > 0 || s.el.clientHeight > 0)) s.sv = 0;
    if (s.gr) s.lx = relLeft(s);
    const dt = max(1, now - s.ts), ui = nowMs() - s.ui < K.INPUT_MS;
    s.ui = 0;
    s.vl = dt < 200 ? ((cur - s.lt) / dt) * 8.33 : 0;
    s.pv = cur === 0 && s.lt > 0 ? s.lt : 0;
    const clp = !ui && !!s.me && (s.cl > 0 || s.lt >= maxP(s) - 2) && isClamp(s, cur);
    s.cl = clp ? max(s.cl, s.lt) : 0;
    s.lt = cur; s.ts = now;
    if (s.p.an === K.ANCHOR_END) s.pi = clp ? s.pi : (maxP(s) - cur) <= 2;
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
  if (s.le.size >= K.MAX_LEASES) for (const [lk, info] of s.le) if (!info.f && !info.c) { s.le.delete(lk); break; }
  if (s.le.size < K.MAX_LEASES || f || c) s.le.set(k, { i, f, c, p });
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

function emitRange(s: VState, start: number, end: number, os: number, oe: number, dedup?: boolean): boolean {
  const sj = s.sj;
  if (dedup) { const k = `${os}:${oe}:${s.tt}`; if (k === s.lk) return false; s.lk = k; }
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
  return s.sj !== sj || !!s.di || !!s.su;
}

function applySpacers(s: VState, spx: number, epx: number, tot: number, rl: Rail | null): void {
  const lim = min(tot, SAFE_NATIVE_EXTENT_PX);
  const top = rl ? cl(spx - rl.o, SAFE_NATIVE_EXTENT_PX) : min(spx, lim);
  setSpacer(s, s.ss, top);
  setSpacer(s, s.es, max(0, lim - max(top, rl ? cl(epx - rl.o, SAFE_NATIVE_EXTENT_PX) : epx)));
  if (rl?.rb) writeTop(s, rl.lp);
}

function reconcileVp(s: VState, force: boolean, dc = false, phys?: number, full?: boolean): void {
  if (s.di || s.su) return;
  if (s.le.size) refreshLeases(s);
  const tot = s.tt, vh = s.vh, totP = totPx(s);
  if (phys === undefined) { phys = relTop(s); if (s.gr) s.lx = relLeft(s); }
  else if (dc && s.sr === s.el) phys = min(phys, maxP(s, totP));
  s.lt = phys;
  if (s.tb && !(s.ac & 4) && tot > 0) setAttr(s.tb, ARIA_ATTRS[4], String(s.th + tot));

  const ov = s.p.ov;
  const oTr = ov !== undefined ? cl(ov, K.MAX_OV) : K.REST_OV;
  const oLd = ov !== undefined ? oTr : min(K.MAX_VEL_OV, ceil(K.REST_OV + (abs(s.vl) / max(1, s.rs)) * 3));
  const ob = s.vl >= 0 ? oTr : oLd, oa = s.vl >= 0 ? oLd : oTr;

  const rl = actRail(s, totP);
  let logTop = phys;
  if (rl) {
    const h = max(1, vh), maxL = max(0, totP - h), maxPh = max(1, SAFE_NATIVE_EXTENT_PX - h), cp = cl(phys, maxPh), maxO = max(0, totP - SAFE_NATIVE_EXTENT_PX);
    rl.rb = false;
    let np = cp, rec = false;
    if (rl.td || (abs(cp - rl.lp) > h * 2 && rl.ik)) {
      logTop = cl((cp / maxPh) * maxL, maxL);
      if (rl.td) rl.o = cl(logTop - cp, maxO); else rec = true;
    } else {
      logTop = cl(rl.o + cp, maxL);
      rec = (cp < K.RAIL_LOW && rl.o > 0) || (cp > K.RAIL_HIGH && rl.o + SAFE_NATIVE_EXTENT_PX < totP);
    }
    if (rec) {
      const no = cl(logTop - K.RAIL_MID, maxO), moved = no !== rl.o;
      rl.o = no; np = cl(logTop - no, maxPh); rl.rb = moved || abs(np - cp) > 0.5;
    }
    rl.lp = np; rl.ik = 1;
  }
  const rb = !!rl?.rb;

  if (s.gr) {
    const tc = max(1, tCols(s)), tr = ceil(tot / tc);
    const r0 = tr > 0 ? max(0, floor(logTop / s.rs) - ob) : 0, r1 = tr > 0 ? min(tr, ceil((logTop + vh) / s.rs) + oa) : 0;
    const raw = s.rt ? abs(s.lx) : max(0, s.lx), inl = s.p.sr === 0 ? min(raw, max(0, tc * s.cs - s.vw)) : raw;
    const co = ov !== undefined ? min(8, ov) : K.REST_OV;
    const c0 = max(0, floor(inl / s.cs) - co), c1 = min(tc, ceil((inl + s.vw) / s.cs) + co);
    const gw: GridWin = { r0, r1, c0, c1, tr, tc, is: c0 * s.cs, ie: max(0, (tc - c1) * s.cs) }, prev = s.lw;
    if (!force && !dc && !rb && !s.le.size && prev && r0 === prev.r0 && r1 === prev.r1 && c0 === prev.c0 && c1 === prev.c1) return;
    const ws = r0 * tc, we = min(tot, r1 * tc);
    if (s.sp && emitRange(s, ws, we, ws, we, true)) return;
    s.lw = gw; s.ws = ws; s.we = we;
    const [b0, b1] = reconcileGrid(s, tc, gw, dc, full);
    applySpacers(s, b0, b1, totP, rl);
    syncRs(s);
    return;
  }

  let vs = 0, ve = 0, rs = 0, re = 0;
  if (tot > 0) { vs = idxAt(s, logTop); ve = min(tot, idxAt(s, logTop + vh) + 1); rs = max(0, vs - ob); re = min(tot, ve + oa); }
  s.ai = vs;
  if (hasItem(s, vs)) s.ak = keyOf(s.rep, itemAt(s, vs), vs);
  if (s.sp && tot > 0 && emitRange(s, vs, ve, rs, re, true)) return;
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
  blw.sort(asc);

  let sIdx = -1;
  if (hasSt && rs > 0) {
    const lim = min(rs, s.it.length);
    if (lim > s.sb || s.si >= lim) {
      const fn = s.rep.vsk!, probe: AotScope = { n: s.rep.f === 1 ? s.rep.iv : '', v: undefined, p: s.rep.s };
      const stop = lim > s.sb ? s.sb : 0;
      let hit = stop ? s.si : -1;
      for (let i = lim - 1; i >= stop; i--) { probe.v = s.it[i]; if (fn(s.h, probe)) { hit = i; break; } }
      s.si = hit;
    }
    s.sb = lim; sIdx = s.si;
  }
  if (sIdx >= 0 && lSet.has(sIdx)) sIdx = -1;

  const reuse = (s.p.fl & K.FLAG_FLAT) !== 0 && !hasSt && !lSet.size && !s.sp && s.we > s.ws && re > rs;
  const pool: Row[] = [], next = new Map<number, Row>();
  for (const [idx, row] of s.rm) {
    if ((idx >= rs && idx < re && hasItem(s, idx)) || lSet.has(idx)) next.set(idx, row);
    else if (reuse) pool.push(row);
    else rmRow(s, row.e);
  }
  const mount = (g: number, val: unknown): Row => {
    const e = createEntry(s.h, s.rep, val, s.el), n = firstEl(s.rep, e);
    if (n && s.rep.f === 1) for (let i = 0; i < 4; i++) if (n.hasAttribute(ARIA_ATTRS[i])) s.am |= 1 << i;
    setRowAria(s, n, g);
    return { i: g, k: keyOf(s.rep, val, g), e, n };
  };
  const ensure = (g: number): void => {
    if (next.has(g) || !hasItem(s, g)) return;
    const val = itemAt(s, g), row = pool.pop();
    if (row) updRow(s, row, g, val, keyOf(s.rep, val, g), full);
    next.set(g, row ?? mount(g, val));
  };
  for (const i of abv) ensure(i);
  for (let i = rs; i < re; i++) ensure(i);
  for (const i of blw) ensure(i);
  for (const r of pool) rmRow(s, r.e);

  if (s.st && s.st.i !== sIdx) { rmRow(s, s.st.e); s.st = null; }
  if (sIdx >= 0 && !s.st) s.st = mount(sIdx, itemAt(s, sIdx));

  let pd = 0;
  if (s.me && s.sp) {
    const m = s.me;
    let w = 0, sum = 0;
    for (let i = 0; i < m.ix.length; i++) {
      const idx = m.ix[i], d = m.dl[i];
      if (idx < m.n && next.has(idx)) { m.ix[w] = idx; m.dl[w++] = d; sum += d; }
      else if (idx < s.ai) pd -= d;
    }
    m.ix.length = m.dl.length = w; m.sd = sum;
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
        setSpacer(s, sp, px); _mv(s.el, sp, cur!.nextSibling); cur = sp;
      }
    }
    cur = moveAfter(s, cur, s.el, r.e);
    pe = idx + 1;
  };
  for (const i of abv) place(i, i === s.st?.i ? s.st : next.get(i));
  for (let i = rs; i < re; i++) place(i, next.get(i));
  for (const i of blw) place(i, next.get(i));

  s.gs.length = gu;
  _mv(s.el, s.es, cur!.nextSibling);
  const prevLog = rl ? rl.o + rl.lp : s.lt;
  let pt = -1;
  if (pd) {
    const had = !!rl;
    rl = actRail(s, totP);
    if (s.pi || prevLog > 0 || s.p.an === K.ANCHOR_END) {
      pt = s.pi ? max(0, totP - s.vh) : max(0, prevLog + pd);
      if (rl) { railJump(s, pt, totP, had && !s.pi); rl.rb ||= rl.lp !== s.lt; }
    }
    if (had && !rl) { s.rl.o = 0; s.rl.rb = false; }
  }
  applySpacers(s, offOf(s, fi), offOf(s, pe < 0 ? fi : pe), totP, rl);
  if (pt >= 0 && !rl && pt !== s.lt) writeTop(s, pt);
  s.rm = next; s.ws = rs; s.we = re;
  syncRs(s);
  if (s.me) mObs(s);
}

function layH(el: Element, keep = -1, s?: VState): number {
  const oh = (el as HTMLElement).offsetHeight;
  if (keep >= 0 && abs(oh - keep) <= 0.5) return keep;
  const gh = el.getBoundingClientRect().height;
  if (!oh && !gh) return 0;
  const cs = s && gcs(s, el), pf = parseFloat;
  if (cs) {
    let h = pf(cs.height);
    if (isFin(h)) {
      if (cs.boxSizing !== 'border-box') for (const k of B_PROPS) h += pf(cs[k]) || 0;
      return h;
    }
  }
  return abs(gh - oh) <= 0.5 ? gh : oh ?? gh;
}

function syncData(s: VState, items: readonly unknown[], full?: boolean): void {
  if (s.di) return;
  const wa = !!s.sr;
  if (!wa && s.h.isConnected) attach(s);

  const preTop = wa && ((s.sa && !s.sc) || (s.sp && !!s.me?.ix.length)) ? relTop(s) : -1;
  s.cl = preTop >= 0 && s.me && isClamp(s, preTop) ? max(s.lt, s.cl) : 0;
  if (preTop >= 0) chkOwn(s, preTop);

  const prevIt = s.it, prevTot = s.tt;
  const outer = s.an === s.sr && s.an !== s.el && !s.gr && !s.sp && !s.pi ? s.an : null;
  const vis = !!outer?.clientHeight;
  if (vis) refreshOrig(s);
  const befH = vis && s.me ? layH(s.el) : 0;
  const ext = outer ? totPx(s) : 0;
  const top = outer && !actRail(s, ext) ? outer.scrollTop - s.oy : -1;
  let pAi = s.ai, pAk = s.ak, pAo = pAi >= 0 ? offOf(s, pAi) : 0;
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
  if (s.st) { rmRow(s, s.st.e); s.st = null; }
  if (s.me && (tot !== prevTot || (!s.sp && items !== prevIt))) mReset(s, prevIt, items);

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
    for (const [k, r] of byK) if (s.sp && s.le.has(k)) rem.set(r.i, r); else rmRow(s, r.e);
    s.rm = rem;
  }

  const past = top > 0 && top >= ext;
  let nExt = outer ? totPx(s) : 0;
  if (outer && (kept || past) && top >= 0 && !actRail(s, nExt)) {
    let tgt = top > 0 || s.p.an === K.ANCHOR_END ? max(0, top + (past ? nExt - ext : shift)) : 0;
    const pRm = s.rm, me = s.me;
    reconcileVp(s, true, true, tgt, full);
    if (past && me && vis) {
      for (const r of s.rm.values()) if (r.n) mSet(me, r.i, layH(r.n, pRm.get(r.i) === r ? szOf(s, r.i) : -1));
      nExt = totPx(s);
      tgt = max(0, top + layH(s.el) - befH);
    }
    const rNow = actRail(s, nExt);
    const nearEnd = !past && (ext !== nExt || me) && top + s.vh >= min(ext, nExt);
    if ((rNow || tgt !== top || nearEnd) && outer.scrollTop !== s.oy + tgt) writeTop(s, tgt);
    if (rNow) reconcileVp(s, true, true, tgt, full);
  } else if (!s.pi && shift) {
    shiftScroll(s, shift, true);
  } else {
    const phys = s.pi && !actRail(s)
      ? maxP(s)
      : (outer && top >= 0 ? top : (preTop >= 0 ? preTop : (wa && !s.rf && !s.pd && !s.sa ? s.lt : undefined)));
    reconcileVp(s, true, true, phys, full);
  }

  const sr = s.sr as HTMLElement | null;
  if (s.rh > s.vh && sr && !isWin(sr) && sr.scrollHeight > sr.clientHeight + 2) { refreshVp(s); reconcileVp(s, true); }
  if (s.pi) jumpTop(s);
  if (di >= 0) {
    const ti = s.tt === 0 ? -1 : min(di, s.tt - 1);
    if (ti >= 0 && !s.rm.has(ti) && hasItem(s, ti)) void scrollIdx(s, ti, { align: 'nearest', behavior: 'instant', focus: false });
    const rr = ti >= 0 ? s.rm.get(ti) : undefined;
    focusRow(rr?.n ?? null, s.el);
    const detail: VirtualFocusRecoveredDetail & { targetKey?: AotKey } = { deletedKey: dk!, targetIndex: ti };
    if (rr) detail.targetKey = rr.k;
    if (s.h.dispatchEvent(new CustomEvent<VirtualFocusRecoveredDetail>('virtualfocusrecovered', { detail, bubbles: true, composed: true, cancelable: true })) && s.d.body) {
      let reg = politeRegions.get(s.d);
      if (!reg?.isConnected) {
        reg = mkEl(s.d, 'div', ['role', 'status', 'aria-live', 'polite', 'aria-atomic', 'true']);
        reg.style.cssText = 'position:fixed;width:1px;height:1px;overflow:hidden;clip-path:inset(50%)';
        s.d.body.appendChild(reg);
        politeRegions.set(s.d, reg);
      }
      reg.textContent = '';
      reg.textContent = `Item removed. ${ti >= 0 ? `Focus moved to item ${ti + 1} of ${s.tt}.` : 'List is empty.'}`;
    }
  }
  if (s.sw && hasItem(s, s.sw.i)) { const w = s.sw; s.sw = null; reconcileVp(s, true, false, s.lt); w.r(true); }
}

// ── Programmatic Scroll, Disposal, SSR Adoption & Engine ────────────

async function scrollIdx(s: VState, index: number, opts: VirtualScrollToOptions = {}): Promise<boolean> {
  if (s.di || s.tt <= 0) return false;
  cancelJump(s);
  const jid = ++s.sj, align = opts.align ?? 'nearest', beh = opts.behavior ?? 'auto';
  const alignTop = (off: number, sz: number, cur: number, tot: number): number => {
    const vh = s.vh, end = off + sz - vh;
    const n = align === 'start' ? off : align === 'end' ? end : align === 'center' ? off - (vh - sz) / 2
      : (off <= cur && off + sz >= cur + vh) ? cur
      : off < cur ? (sz > vh ? end : off)
      : off + sz > cur + vh ? (sz > vh ? off : end) : cur;
    return cl(n, max(0, tot - vh));
  };
  const wait = (raf?: boolean): Promise<boolean> => new Promise((res) => {
    let id = 0;
    const re = !raf && !!s.rp, done = (): void => { if (s.rw !== done) return; s.rw = null; cAF(id); res(re); };
    s.rw = done;
    if (raf) { id = rAF(done); return; }
    const fn = (s.h as unknown as { $whenRendered?: (cb?: () => void) => Promise<void> }).$whenRendered;
    if (typeof fn === 'function') {
      try {
        if (!re) {
          const p = s.rp = fn.call(s.h, NOOP);
          const fin = (): void => { if (s.rp === p) { s.rp = null; s.rw?.(); } };
          void p.then(fin, fin);
        }
        return;
      } catch { /* fallback */ }
    }
    done();
  });
  const ok = (): boolean => s.sj === jid && chkOwn(s);
  s.vi = true; s.pd = false; s.sa = true; refreshOrig(s);
  try {
    const ci = cl(floor(index), s.tt - 1), tc = s.gr ? tCols(s) : 1;
    const tot = totPx(s), nxt = alignTop(s.gr ? floor(ci / tc) * s.rs : offOf(s, ci), s.gr ? s.rs : szOf(s, ci), logTopOf(s), tot);
    const rl = actRail(s, tot), physTop = rl ? railJump(s, nxt, tot) : nxt;
    let physLeft: number | undefined;
    if (s.gr && s.p.cs) {
      const co = (ci % tc) * s.cs, lx = abs(relLeft(s));
      if (co < lx || co + s.cs > lx + s.vw) physLeft = max(0, co - floor((s.vw - s.cs) / 2));
    }
    const r = s.sr;
    if (writeTop(s, physTop, rl?.rb ? 'instant' : beh, physLeft) && r) {
      const dstT = s.oy + physTop, dstL = physLeft !== undefined ? s.ox + physLeft : undefined, d = scEl(s, r);
      const near = (t: number): boolean =>
        abs(sPos(r) - cl(dstT, max(0, d.scrollHeight - s.vh))) <= t
        && (dstL === undefined || abs(abs(sPos(r, true)) - cl(dstL, max(0, d.scrollWidth - s.vw))) <= t);
      if (!near(1.5) && (!await new Promise<boolean>((resolve) => {
        let raf = 0, ly = sPos(r), lx = abs(sPos(r, true)), idle = 0;
        const fin = (ok: boolean): void => { if (s.sc !== fin) return; s.sc = null; cAF(raf); resolve(ok && near(4)); };
        const tick = (): void => {
          raf = 0;
          if (s.sc !== fin) return;
          const y = sPos(r), x = abs(sPos(r, true));
          if (abs(y - ly) < 0.5 && abs(x - lx) < 0.5) idle++; else { idle = 0; ly = y; lx = x; }
          if ((near(1.5) && idle >= 2) || idle >= 30) fin(true); else raf = rAF(tick);
        };
        s.sc = fin; raf = rAF(tick);
      }) || s.sj !== jid)) return false;
    }
    if (s.p.an === K.ANCHOR_END) s.pi = ci === s.tt - 1;
    reconcileVp(s, true);
    if (s.sj !== jid) return false;
    if (s.sp && !hasItem(s, ci)) {
      const hi = min(s.tt, ci + 40);
      if (emitRange(s, ci, hi, ci, hi)) return false;
      if (!hasItem(s, ci) && (!await new Promise<boolean>((res) => { s.sw = { i: ci, r: res }; }) || s.sj !== jid)) return false;
    }
    while (await wait()) if (!ok()) return false;
    if (!ok()) return false;
    if (s.me) {
      let idle = 0;
      for (let pass = 0; ; pass++) {
        let ch = false, da = 0;
        if (s.el.clientWidth || s.el.clientHeight) {
          for (const row of s.rm.values()) {
            if (!row.n?.isConnected) continue;
            const d = mSet(s.me, row.i, layH(row.n, -1, s));
            if (d) { ch = true; if (row.i < s.ai) da += d; }
          }
        }
        if (da && !s.pi && align === 'nearest') shiftScroll(s, da);
        const nt = totPx(s), cur = logTopOf(s), nl = alignTop(offOf(s, ci), szOf(s, ci), cur, nt);
        const moved = abs(nl - cur) > 1 || !s.rm.has(ci);
        if (!ch && !moved) break;
        if (pass >= 127 || (!ch && ++idle >= 4)) return false;
        if (ch) idle = 0;
        if (moved) jumpTop(s, nl, nt);
        reconcileVp(s, true);
        if (s.sj !== jid) return false;
        if ((pass & 7) === 7) { await wait(true); if (!ok()) return false; }
        await wait();
        if (!ok()) return false;
      }
    }
    const row = s.rm.get(ci);
    if (opts.focus && row) focusRow(row.n, s.el);
    return !!row;
  } finally {
    if (s.sj === jid) s.sa = false;
  }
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
    const el = c as HTMLElement, anc = rep.a, endM = marker?.end ?? null;
    const wu = (G as { __webui?: { virtualSeeds?: VirtualSeedV1[] } }).__webui;
    const seeds = Array.isArray(wu?.virtualSeeds) ? wu.virtualSeeds : undefined;
    if (seeds?.length) {
      const rt = el.getRootNode() as ParentNode, st: ParentNode[] = [rt];
      if (el.ownerDocument && el.ownerDocument !== rt) st.push(el.ownerDocument);
      while (st.length && seeds.length) for (const n of st.pop()!.querySelectorAll('*')) {
        if (!savedSeeds.has(n)) {
          const raw = n.getAttribute('data-wv-seed');
          if (raw) {
            n.removeAttribute('data-wv-seed');
            const id = Number(raw), i = isFin(id) ? seeds.findIndex((x) => x?.id === id) : -1;
            if (i >= 0) {
              savedSeeds.set(n, seeds.splice(i, 1)[0]);
              if (!seeds.length) delete wu!.virtualSeeds;
            }
          }
        }
        if (n.shadowRoot) st.push(n.shadowRoot);
      }
    }
    if (endM) stale.push(endM);
    let seed: VirtualSeedV1 | undefined;
    for (let x = anc?.nextSibling ?? null; x && x !== endM; x = x.nextSibling) {
      if ((seed = savedSeeds.get(x as Element))) { savedSeeds.delete(x as Element); break; }
    }
    const s = mkState(host, rep, plan, el, items);
    loadData(s, items, seed);
    if (s.me) mReset(s);
    rep.vh = s; rep.ve = endM ?? s.es; rep.y = hasCol;
    const hydRow = (par: HTMLElement, g: number, st: Comment, en: Node | null): Row | null => {
      const known = hasCol && hasItem(s, g);
      if (!known) host.$us = true;
      const val = known ? itemAt(s, g) : undefined;
      let e: AotLeafRow | AotView | null;
      if (rep.f === 0) e = rep.b.y(st, val, known);
      else {
        const ch = rep.b.y(host, par, { n: rep.iv, v: val, p: rep.s, b: rep.b, k: known, pr: host.$i(rep.col, rep.s) }, st, en);
        ch.p = rep.o; registerHydratedRange(ch, st, en); e = ch;
      }
      return e ? { i: g, k: keyOf(rep, val, g), e, n: firstEl(rep, e) } : null;
    };
    const put = (par: HTMLElement, g: number, st: Comment, en: Node | null): void => {
      const row = hydRow(par, g, st, en);
      if (row) s.rm.set(g, row);
      stale.push(st);
    };

    let fs: Element | null = null, fe: Element | null = null, s0: Comment | null = null, s1: Comment | null = null;
    const isAria = s.gr && (plan.fl & K.FLAG_ARIA_GRID) !== 0;
    const tc = s.gr ? max(1, seed?.grid ? seed.grid[2] : tCols(s)) : 1;
    const c0 = seed?.grid ? seed.grid[0] : 0, c1 = c0 + (seed?.grid ? seed.grid[1] : tc);
    const sIdx = seed?.start ?? s.ds, fm: Comment[] = [];
    for (let cur = anc?.nextSibling ?? null; cur && cur !== endM; cur = cur.nextSibling) {
      if (cur.nodeType === 1) {
        const ce = cur as HTMLElement, sp = ce.getAttribute(SP_ATTR);
        if (sp?.endsWith('start')) fs = ce;
        else if (sp?.endsWith('end')) fe = ce;
        else if (sp === 'gap') s.gs.push(ce);
        else if (isAria) {
          const rv = ce.getAttribute('data-wv-row');
          if (rv !== null) {
            const r = Number(rv), rm: Comment[] = [];
            s.gw.set(r, ce);
            for (let ch = ce.firstChild; ch; ch = ch.nextSibling) if (ch.nodeType === 8 && (ch as Comment).data === 'wi') rm.push(ch as Comment);
            for (let k = 0; k < rm.length; k++) put(ce, max(r * tc + c0, sIdx) + k, rm[k], rm[k + 1] ?? null);
            styleAriaRow(s, ce, r, c0, c1, EMPTY as readonly number[]);
          }
        }
      } else if (cur.nodeType === 8) {
        const d = (cur as Comment).data;
        if (d === 'wvs') s0 = cur as Comment; else if (d === '/wvs') s1 = cur as Comment;
        else if (s.gr && !isAria && d === 'wi') fm.push(cur as Comment);
      }
    }
    if (fs) s.ss = fs;
    if (fe) s.es = fe;
    if (s.gr && anc) {
      if (!fs) _mv(el, s.ss, anc.nextSibling);
      if (!fe) _mv(el, s.es, endM?.parentNode === el ? endM : null);
      const r0 = floor(sIdx / tc), rem = max(0, s.tt - sIdx), av = s.sp ? min(items.length, rem) : rem, sEnd = sIdx + av, tr = ceil(s.tt / tc);
      if (!isAria && fm.length) {
        let m = 0;
        for (let r = r0; r < tr && m < fm.length; r++) {
          for (let g = max(r * tc + c0, sIdx), rc1 = min(r * tc + c1, sEnd); g < rc1 && m < fm.length; g++, m++) put(el, g, fm[m], fm[m + 1] ?? fe ?? endM);
        }
      }
      const rr = isAria ? s.gw.size : (av > 0 ? min(tr - r0, ceil((sEnd - r0 * tc) / tc)) : 0);
      s.lw = { r0, r1: min(tr, r0 + rr), c0, c1: min(tc, c1), tr, tc, is: c0 * s.cs, ie: max(0, (tc - c1) * s.cs) };
      applyGridBox(s, s.lw, false, false);
    } else {
      if (s0 && s1 && seed?.stickyIndex !== undefined) { s.st = hydRow(el, seed.stickyIndex, s0, s1); stale.push(s0, s1); }
      const im = marker?.items ?? (EMPTY as unknown as Comment[]);
      for (let j = 0; j < im.length; j++) put(el, sIdx + j, im[j], im[j + 1] ?? fe ?? endM);
      s.ws = sIdx; s.we = sIdx + im.length;
    }

    syncRs(s);
    afterHydrateRoot(() => {
      if (s.di) return;
      rep.ve = s.es;
      if (s.st && !s.st.n) s.st.n = firstEl(rep, s.st.e);
      attach(s);
      const tc2 = s.gr ? tCols(s) : 1, act = activeEl(s.d);
      for (const r of s.rm.values()) {
        if (!r.n) r.n = firstEl(rep, r.e);
        if (isAria) colAria(s, r.n, r.i % tc2); else setRowAria(s, r.n, r.i);
        if (r.n) { const f = hasDesc(r.n, act), p = hasPop(r.n); if (f || p) acquireLease(s, r.k, r.i, f, false, p); }
      }
      if (s.pi && relTop(s) > 2) s.pi = false;
      if (hasCol || s.sp) {
        reconcileVp(s, true, false, s.pi ? maxP(s) : undefined);
        if (s.pi) jumpTop(s);
      }
    });
    return true;
  },

  sync(host: AotHost, rep: AotRepeat, items: readonly unknown[], full?: boolean): void {
    const plan = rep.vp;
    if (!plan) return;
    const st = rep.vh as VState | undefined;
    if (st) { syncData(st, items, full); return; }
    const mount = (el: HTMLElement, it: readonly unknown[], fl?: boolean): void => {
      const s = mkState(host, rep, plan, el, it); rep.vh = s; rep.ve = s.es; syncData(s, it, fl);
    };
    const c = rep.c;
    if (c?.nodeType !== 1 || !c.isConnected) {
      const q = pendingMounts.has(rep);
      pendingMounts.set(rep, { it: items, fl: !!full });
      if (!q) {
        queueMicrotask(() => {
          const p = pendingMounts.get(rep);
          if (!p) return;
          pendingMounts.delete(rep);
          if (!rep.vh && rep.c?.nodeType === 1 && host.isConnected) mount(rep.c as HTMLElement, p.it, p.fl);
        });
      }
      return;
    }
    mount(c as HTMLElement, items, full);
  },

  dispose(_host: AotHost, rep: AotRepeat, rm: boolean | 2): void {
    pendingMounts.delete(rep);
    const s = rep.vh as VState | undefined;
    if (!s || s.di) return;
    s.di = true; detach(s);
    if (s.me) { s.me.doc = s.me.b = null; s.me = null; }
    const drop = (r: Row): void => { if (rep.f === 1) disposeView(s.h, r.e as AotView, rm); else if (rm === true) rmRow(s, r.e); };
    if (s.st) { drop(s.st); s.st = null; }
    if (rep.f === 1) rep.vst = undefined;
    for (const r of s.rm.values()) drop(r);
    s.rm.clear(); s.le.clear();
    const sn = savedContainers.get(s.el);
    if (sn) {
      savedContainers.delete(s.el);
      for (let i = 0; i < CP.SAVED; i++) s.el.style[C_PROPS[i]] = sn.s[i];
      if (sn.ar) s.el.removeAttribute(ARIA_ATTRS[4]);
      if (sn.ac) s.el.removeAttribute(ARIA_ATTRS[5]);
    }
    if (rm === true) {
      for (const w of s.gw.values()) w.remove();
      for (const g of s.gs) g.remove();
      s.pr?.remove(); s.ss.remove(); s.es.remove();
    }
    s.gw.clear(); s.gs.length = 0; rep.ve = null; s.pr = null;
    const set = hostStates.get(s.h);
    if (set && (set.delete(s), !set.size)) hostStates.delete(s.h);
  },

  scrollToIndex(host: AotHost, index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    const s = pickState(host, options?.target);
    return s ? scrollIdx(s, index, options) : Promise.resolve(false);
  },

  scrollToKey(host: AotHost, key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    const s = pickState(host, options?.target);
    if (!s || s.di) return Promise.resolve(false);
    let g = -1;
    for (const r of s.rm.values()) if (r.k === key) { g = r.i; break; }
    if (g < 0) g = findKey(s, key);
    return g >= 0 ? scrollIdx(s, g, options) : Promise.resolve(false);
  },

  onConnect: resHost,
  onDisconnect: susHost,
});