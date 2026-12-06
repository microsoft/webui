// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in 1D fixed-pitch virtualizer kernel (`@microsoft/webui-framework/virtual/fixed.js`).
 *
 * Uses module-local free functions and a compact state record so minifiers
 * mangle every internal symbol and minimize parsed/compiled JS memory in V8.
 */

import type {
  RepeatBinding,
  RepeatKey,
  ScopeFrame,
  TemplateInstance,
} from '../element/types.js';
import { evaluateCondition } from '../template-conditions.js';
import { TemplateElement } from '../template-element.js';
import type {
  CompiledEventArgs,
  TemplateBlockMeta,
  VirtualFocusRecoveredDetail,
  VirtualPlanV1,
  VirtualRangeDetail,
  VirtualScrollToOptions,
  VirtualSeedV1,
} from '../template-types.js';
import {
  announcePolite,
  consumeSeedById,
  containsAcrossShadow,
  createSpacerElement,
  deepActiveElement,
  detectAuthoredAriaPosMask,
  ensureVirtualBaseCss,
  extractItemKey,
  firstRowElement,
  focusRowElement,
  hasOpenPopoverOrDialog,
  moveInstanceAfter,
  moveNodeBefore,
  readSeedId,
  resolveInstanceAriaPosMask,
  resolveNonNegativeInt,
  setRowAriaPosition,
  setSpacerHeight,
} from './dom.js';
import {
  ANCHOR_END,
  CONTAINER_LIST,
  CONTAINER_TABLE_BODY,
  DEFAULT_REST_OVERSCAN,
  FLAG_HAS_STICKY,
  FLAG_PURE_FLAT_ROW,
  MAX_EXPLICIT_OVERSCAN,
  MAX_INTERACTION_LEASES,
  MAX_VELOCITY_LEADING_OVERSCAN,
  MODE_GRID,
  MODE_MEASURED,
  SAFE_NATIVE_EXTENT_PX,
  type GridStrategy,
  type GridViewportResult,
  type MeasuredEngine,
  type MeasuredEngineFactory,
  type RailEngineFactory,
  type RailFrameResult,
  type RailState,
  type RenderedRow,
  type VirtualHostElement,
} from './types.js';

export {
  createSpacerElement,
  extractItemKey,
  firstRowElement,
  moveInstanceAfter,
  moveNodeBefore,
  resolveInstanceAriaPosMask,
  setRowAriaPosition,
  setSpacerHeight,
};

declare const __WEBUI_DEV__: boolean;

declare module '../template-element.js' {
  interface TemplateElement {
    $scrollToIndex(index: number, options?: VirtualScrollToOptions): Promise<boolean>;
    $scrollToKey(key: string | number, options?: VirtualScrollToOptions): Promise<boolean>;
  }
}

declare global {
  interface HTMLElementEventMap {
    'virtual-range': CustomEvent<VirtualRangeDetail>;
    virtualfocusrecovered: CustomEvent<VirtualFocusRecoveredDetail>;
  }
}

let measuredFactory: MeasuredEngineFactory | undefined;
let gridStrategy: GridStrategy | undefined;
let railFactory: RailEngineFactory | undefined;
let pureFlatReuseEnabled = true;

export function __setPureFlatReuseEnabled(enabled: boolean): void {
  pureFlatReuseEnabled = enabled;
}
export function registerMeasuredEngine(factory: MeasuredEngineFactory): void {
  measuredFactory = factory;
}
export function registerGridStrategy(strategy: GridStrategy): void {
  gridStrategy = strategy;
}
export function registerRailEngine(factory: RailEngineFactory): void {
  railFactory = factory;
}

const EMPTY: readonly unknown[] = [];
const warned = new Set<string>();
const hostStates = new WeakMap<VirtualHostElement, Set<VState>>();
const bindingStates = new WeakMap<RepeatBinding, VState>();

function warnOnce(id: string, msg: string): void {
  if (typeof __WEBUI_DEV__ !== 'undefined' && !__WEBUI_DEV__) return;
  if (warned.has(id)) return;
  warned.add(id);
  console.warn(msg);
}

interface LeaseInfo {
  i: number;
  f: boolean;
  c: boolean;
  p: boolean;
}

interface ScrollWaiter {
  i: number;
  r: (ok: boolean) => void;
}

interface VState extends EventListenerObject {
  h: VirtualHostElement;
  b: RepeatBinding;
  p: VirtualPlanV1;
  el: HTMLElement;
  anc: HTMLElement | null;
  sr: HTMLElement | Window | null;
  sp: boolean;
  gr: boolean;
  ls: boolean;
  am: number;
  ac: number;
  tb: HTMLTableElement | null;
  th: number;
  tbc: boolean;
  kp: string | undefined;
  rsPx: number;
  csPx: number;
  vh: number;
  vw: number;
  rtl: boolean;
  vis: boolean;
  pend: boolean;
  pr: HTMLElement | null;
  ss: Element;
  es: Element;
  gs: Element[];
  rows: Map<number, RenderedRow>;
  gw: Map<number, HTMLElement>;
  le: Map<RepeatKey, LeaseInfo>;
  st: RenderedRow | null;
  sg: Element | null;
  me: MeasuredEngine | null;
  rl: RailState | null;
  ws: number;
  we: number;
  lgw: GridViewportResult | null;
  tot: number;
  ds: number;
  items: readonly unknown[];
  ak: RepeatKey | undefined;
  ai: number;
  ao: number;
  pin: boolean;
  prog: boolean;
  oy: number;
  ox: number;
  lst: number;
  lts: number;
  vel: number;
  lrk: string;
  raf: number;
  sus: boolean;
  dis: boolean;
  so: ResizeObserver | null;
  io: IntersectionObserver | null;
  sw: ScrollWaiter | null;
  sv: number;
}

const UNIT_PX: Record<string, number> = {
  rem: 16, em: 16, pc: 16, lh: 24, rlh: 24,
  pt: 96 / 72, in: 96, cm: 96 / 2.54, mm: 96 / 25.4, q: 96 / 101.6,
};

function estimateUnitPx(val: number, unit: string | undefined, vh: number, vw: number): number {
  if (!unit) return val;
  const fixed = UNIT_PX[unit];
  if (fixed) return val * fixed;
  if (unit === 'vmin') return (val * Math.min(vh, vw)) / 100;
  if (unit === 'vmax') return (val * Math.max(vh, vw)) / 100;
  if (unit.endsWith('vh') || unit === 'vb') return (val * vh) / 100;
  if (unit.endsWith('vw') || unit === 'vi') return (val * vw) / 100;
  return val * 10;
}

function isOnVerticalScrollbar(s: VState, e: PointerEvent): boolean {
  const r = s.sr;
  if (!r) return false;
  if (isWin(r)) return s.rtl ? e.clientX <= 0 : e.clientX >= s.vw;
  const rect = r.getBoundingClientRect();
  return s.rtl
    ? e.clientX <= rect.left + r.clientLeft
    : e.clientX >= rect.left + r.clientLeft + r.clientWidth;
}

function handleVirtualEvent(this: VState, e: Event): void {
  const t = e.type;
  if (t === 'scroll') scheduleScroll(this);
  else if (t === 'resize') { refreshViewport(this); scheduleScroll(this); }
  else if (t === 'wheel' || t === 'keydown') {
    if (this.rl) { this.rl.lastInputKind = 0; this.rl.setThumbDragging(false); }
  } else if (t === 'pointerdown') {
    if (this.rl && isOnVerticalScrollbar(this, e as PointerEvent)) this.rl.setThumbDragging(true);
  } else if (t === 'pointerup' || t === 'pointercancel') {
    if (this.rl && this.rl.thumbDragging) this.rl.setThumbDragging(false);
  } else if (t === 'focusin') handleFocusIn(this, e);
  else if (t === 'focusout' || t === 'toggle') refreshLeases(this);
  else if (t === 'compositionstart') handleComp(this, e, true);
  else if (t === 'compositionend') handleComp(this, e, false);
}

function findEnclosingById(el: HTMLElement, id: string): HTMLElement | null {
  let cur: HTMLElement | null = el.parentElement;
  while (cur) {
    if (cur.id === id) return cur;
    cur = cur.parentElement;
  }
  return null;
}

function resolveTableMeta(el: HTMLElement): { tb: HTMLTableElement | null; th: number; tbc: boolean } {
  const tb = (el.parentElement?.localName === 'table'
    ? el.parentElement
    : el.closest('table')) as HTMLTableElement | null;
  if (!tb) return { tb: null, th: 0, tbc: false };
  let th = 0;
  for (let c = tb.firstElementChild; c; c = c.nextElementSibling) {
    if (c.localName === 'thead') {
      for (let r = c.firstElementChild; r; r = r.nextElementSibling) {
        if (r.localName === 'tr') th++;
      }
    }
  }
  return { tb, th, tbc: tb.hasAttribute('aria-rowcount') };
}

function syncTableRowCount(s: VState): void {
  if (!s.tb || s.tbc || s.tot <= 0) return;
  const val = String(s.th + s.tot);
  if (s.tb.getAttribute('aria-rowcount') !== val) s.tb.setAttribute('aria-rowcount', val);
}

function rowAria(s: VState, r: RenderedRow, g: number): void {
  setRowAriaPosition(r.element, g, s.tot, s.ls, resolveInstanceAriaPosMask(s.h, r.instance, s.am, s.b.owner.fragment), s.th);
}

function createState(
  host: VirtualHostElement,
  binding: RepeatBinding,
  plan: VirtualPlanV1,
  el: HTMLElement,
  anc: HTMLElement | null,
): VState {
  ensureVirtualBaseCss(el);
  const doc = host.ownerDocument;
  const gr = plan.m === MODE_GRID;
  const sp = plan.ct !== undefined;
  const rsPx = Math.max(1, estimateUnitPx(plan.rs, plan.ru, 600, 800));
  const csPx = Math.max(1, estimateUnitPx(plan.cs ?? plan.rs, plan.cu ?? plan.ru, 600, 800));
  let me: MeasuredEngine | null = null;
  if (plan.m === MODE_MEASURED) {
    if (measuredFactory) me = measuredFactory.create(rsPx, sp);
    else if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnOnce('m', `[WebUI] <${host.localName}> uses virtual-estimate-size without '@microsoft/webui-framework/virtual/measured.js'.`);
    }
  }
  if (gr && !gridStrategy && (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)) {
    warnOnce('g', `[WebUI] <${host.localName}> uses virtual-column-size without '@microsoft/webui-framework/virtual/grid.js'.`);
  }
  const ac = (el.hasAttribute('aria-rowcount') ? 1 : 0) | (el.hasAttribute('aria-colcount') ? 2 : 0);
  const tMeta = plan.ck === CONTAINER_TABLE_BODY
    ? resolveTableMeta(el)
    : { tb: null, th: -1, tbc: false };
  const s: VState = {
    h: host, b: binding, p: plan, el, anc, sr: null,
    sp, gr, ls: plan.ck === CONTAINER_LIST,
    am: detectAuthoredAriaPosMask(host.$block(binding.blockIndex, binding.owner.fragment), true),
    ac, tb: tMeta.tb, th: tMeta.th, tbc: tMeta.tbc,
    kp: binding.keyState?.path,
    rsPx, csPx, vh: 600, vw: 800, rtl: false, vis: true, pend: false, pr: null,
    ss: createSpacerElement(doc, plan, gr ? 'grid-start' : 'start'),
    es: createSpacerElement(doc, plan, gr ? 'grid-end' : 'end'),
    gs: [], rows: new Map(), gw: new Map(), le: new Map(),
    st: null, sg: null, me, rl: railFactory ? railFactory.create() : null,
    ws: 0, we: 0, lgw: null, tot: 0, ds: 0, items: EMPTY,
    ak: undefined, ai: -1, ao: 0, pin: plan.an === ANCHOR_END, prog: false,
    oy: 0, ox: 0, lst: 0, lts: 0, vel: 0, lrk: '', raf: 0,
    sus: false, dis: false, so: null, io: null, sw: null, sv: 0,
    handleEvent: handleVirtualEvent,
  };
  let set = hostStates.get(host);
  if (!set) { set = new Set(); hostStates.set(host, set); }
  set.add(s);
  bindingStates.set(binding, s);
  return s;
}

function isWin(r: HTMLElement | Window): r is Window {
  return typeof (r as Window).scrollY === 'number';
}

/** Refresh cached viewport dimensions and RTL direction (called on attach/resize, never on scroll). */
function refreshViewport(s: VState): void {
  const doc = s.h.ownerDocument;
  const win = doc.defaultView;
  s.rtl = Boolean(win && typeof win.getComputedStyle === 'function' && win.getComputedStyle(s.el).direction === 'rtl');
  const winH = win?.innerHeight || doc.documentElement.clientHeight || 600;
  const winW = win?.innerWidth || doc.documentElement.clientWidth || 800;
  const r = s.sr;
  if (!r || isWin(r)) {
    s.vh = winH;
    s.vw = winW;
    return;
  }
  const ch = r.clientHeight;
  const cw = r.clientWidth;
  s.vh = !ch || (ch > winH && r.scrollHeight <= ch + 2) ? winH : ch;
  s.vw = !cw || (cw > winW && r.scrollWidth <= cw + 2) ? winW : cw;
}

function updateOriginFromRects(s: VState, cr: DOMRectReadOnly, rr: DOMRectReadOnly | null): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  if (isWin(r)) {
    s.oy = Math.max(0, cr.top + r.scrollY);
    s.ox = s.rtl
      ? Math.max(0, ((rr ? rr.right : s.vw) - cr.right) - r.scrollX)
      : Math.max(0, cr.left + r.scrollX);
  } else if (rr) {
    s.oy = Math.max(0, cr.top - rr.top + r.scrollTop);
    s.ox = s.rtl
      ? Math.max(0, (rr.right - cr.right) - r.scrollLeft)
      : Math.max(0, cr.left - rr.left + r.scrollLeft);
  }
}

function refreshOrigin(s: VState): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  updateOriginFromRects(s, s.el.getBoundingClientRect(), isWin(r) ? null : r.getBoundingClientRect());
}

function relTop(s: VState): number {
  const r = s.sr;
  return r ? Math.max(0, (isWin(r) ? r.scrollY : r.scrollTop) - s.oy) : 0;
}

function relLeft(s: VState): number {
  const r = s.sr;
  if (!r) return 0;
  const raw = isWin(r) ? r.scrollX : r.scrollLeft;
  return s.rtl ? Math.min(0, raw + s.ox) : Math.max(0, raw - s.ox);
}

function writeTop(s: VState, val: number, behavior: ScrollBehavior = 'auto'): void {
  const r = s.sr;
  if (!r) return;
  const target = Math.max(0, s.oy + val);
  s.prog = true;
  if (isWin(r)) r.scrollTo({ top: target, behavior });
  else if (behavior === 'smooth' && typeof r.scrollTo === 'function') r.scrollTo({ top: target, behavior });
  else r.scrollTop = target;
  s.lst = val;
  queueMicrotask(() => { s.prog = false; });
}

function writeLeft(s: VState, val: number): void {
  const r = s.sr;
  if (!r) return;
  const mag = Math.max(0, s.ox + val);
  const target = s.rtl ? -mag : mag;
  if (isWin(r)) r.scrollTo({ left: target });
  else r.scrollLeft = target;
}

function totalCols(s: VState): number {
  const cp = s.p.cp;
  if (typeof cp === 'number' && cp > 0) return cp;
  if (typeof cp === 'string') return Math.max(1, resolveNonNegativeInt(s.h.$resolveValue(cp, s.b.scope), 1));
  return 1;
}

function offOf(s: VState, i: number): number {
  return s.me ? s.me.offsetOf(i) : i * s.rsPx;
}

function sizeOf(s: VState, i: number): number {
  return s.me ? s.me.sizeOf(i) : s.rsPx;
}

function totalPx(s: VState): number {
  if (s.gr) return Math.ceil(s.tot / totalCols(s)) * s.rsPx;
  return s.me ? s.me.totalSize() : s.tot * s.rsPx;
}

function idxAt(s: VState, y: number): number {
  if (s.tot <= 0) return 0;
  if (s.me) return s.me.indexAtOffset(y);
  const i = Math.floor(Math.max(0, y) / s.rsPx);
  return i >= s.tot ? s.tot - 1 : i;
}

function logicalTop(s: VState): number {
  const phys = relTop(s);
  return s.rl && totalPx(s) > SAFE_NATIVE_EXTENT_PX ? s.rl.logicalOriginPx + phys : phys;
}

function scrollToBottom(s: VState): void {
  const vh = s.vh;
  const tot = totalPx(s);
  const maxL = Math.max(0, tot - vh);
  if (s.rl && tot > SAFE_NATIVE_EXTENT_PX) {
    const res = s.rl.scrollToLogical(maxL, vh, tot, maxL, tot);
    writeTop(s, res.physicalScrollTop);
  } else {
    writeTop(s, Math.max(0, Math.min(tot, SAFE_NATIVE_EXTENT_PX) - vh));
  }
}

function ensureProbe(s: VState): HTMLElement | null {
  if (!s.p.ru && !s.p.cu) return null;
  if (!s.pr) {
    const pr = s.h.ownerDocument.createElement('span');
    pr.setAttribute('aria-hidden', 'true');
    pr.setAttribute('role', 'presentation');
    pr.setAttribute('data-wv-probe', '');
    // Measure 10x the authored CSS length via ResizeObserver for sub-pixel precision.
    pr.style.blockSize = s.p.ru ? `${s.p.rs * 10}${s.p.ru}` : '0px';
    pr.style.inlineSize = s.p.cu ? `${(s.p.cs ?? s.p.rs) * 10}${s.p.cu}` : '0px';
    s.pr = pr;
  }
  const host = s.p.ck === CONTAINER_TABLE_BODY ? s.ss.firstElementChild : s.ss;
  if (host && s.pr.parentNode !== host) host.appendChild(s.pr);
  return s.pr;
}

function attach(s: VState): void {
  ensureVirtualBaseCss(s.el);
  if (!s.anc && typeof s.p.sr === 'string') s.anc = findEnclosingById(s.el, s.p.sr);
  if (s.p.ck === CONTAINER_TABLE_BODY && !s.tb) {
    const tMeta = resolveTableMeta(s.el);
    s.tb = tMeta.tb;
    s.th = tMeta.th;
    s.tbc = tMeta.tbc;
  }
  const win = s.h.ownerDocument.defaultView ?? window;
  const r: HTMLElement | Window = s.p.sr === 1 ? win : (s.anc ?? s.el);
  s.sr = r;
  refreshViewport(s);
  if (s.p.ru) s.rsPx = Math.max(1, estimateUnitPx(s.p.rs, s.p.ru, s.vh, s.vw));
  if (s.p.cu) s.csPx = Math.max(1, estimateUnitPx(s.p.cs ?? s.p.rs, s.p.cu, s.vh, s.vw));
  refreshOrigin(s);

  r.addEventListener('scroll', s, { passive: true });
  r.addEventListener('wheel', s, { passive: true });
  r.addEventListener('keydown', s, { passive: true });
  if (s.rl) {
    r.addEventListener('pointerdown', s, { passive: true });
    win.addEventListener('pointerup', s, { passive: true });
    win.addEventListener('pointercancel', s, { passive: true });
  }
  if (isWin(r)) r.addEventListener('resize', s, { passive: true });

  const probe = ensureProbe(s);
  if (typeof ResizeObserver === 'function' && (!isWin(r) || probe)) {
    s.so = new ResizeObserver((entries) => {
      if (s.dis || s.sus) return;
      let resized = false;
      let pitchChanged = false;
      for (let i = 0; i < entries.length; i++) {
        const entry = entries[i];
        if (s.pr && entry.target === s.pr) {
          const bbs = entry.borderBoxSize?.[0];
          if (s.p.ru) {
            const nextRs = (bbs ? bbs.blockSize : entry.contentRect.height) / 10;
            if (nextRs > 0 && Math.abs(nextRs - s.rsPx) > 0.01) { s.rsPx = nextRs; pitchChanged = true; }
          }
          if (s.p.cu) {
            const nextCs = (bbs ? bbs.inlineSize : entry.contentRect.width) / 10;
            if (nextCs > 0 && Math.abs(nextCs - s.csPx) > 0.01) { s.csPx = nextCs; pitchChanged = true; }
          }
        } else {
          resized = true;
        }
      }
      if (resized) {
        refreshViewport(s);
        if (!s.io) refreshOrigin(s);
      }
      if (pitchChanged) {
        if (s.me) s.me.reset(s.tot, s.sp, s.rsPx, s.items, s.items, s.kp);
        reconcileViewport(s, true);
      } else if (resized) {
        scheduleScroll(s);
      }
    });
    if (!isWin(r)) s.so.observe(r);
    if (probe) s.so.observe(probe, { box: 'border-box' });
  }

  // Outer scroll roots use IntersectionObserver to skip work while scrolled far
  // away and refresh origin without synchronous getBoundingClientRect readbacks.
  if (r !== s.el && typeof IntersectionObserver === 'function') {
    s.io = new IntersectionObserver((entries) => {
      if (s.dis || s.sus || entries.length === 0) return;
      const entry = entries[entries.length - 1];
      s.vis = entry.isIntersecting;
      updateOriginFromRects(s, entry.boundingClientRect, entry.rootBounds);
      if (s.vis && s.pend) {
        s.pend = false;
        reconcileViewport(s, true);
      }
    }, { root: isWin(r) ? null : r, rootMargin: '100% 0px' });
    s.io.observe(s.el);
  }

  s.el.addEventListener('focusin', s);
  s.el.addEventListener('focusout', s);
  s.el.addEventListener('compositionstart', s);
  s.el.addEventListener('compositionend', s);
  s.el.addEventListener('toggle', s, true);
}

function detach(s: VState): void {
  if (s.raf) { cancelAnimationFrame(s.raf); s.raf = 0; }
  if (s.sr) {
    s.sr.removeEventListener('scroll', s);
    s.sr.removeEventListener('wheel', s);
    s.sr.removeEventListener('keydown', s);
    if (s.rl) {
      s.sr.removeEventListener('pointerdown', s);
      const win = s.h.ownerDocument.defaultView ?? window;
      win.removeEventListener('pointerup', s);
      win.removeEventListener('pointercancel', s);
      s.rl.setThumbDragging(false);
    }
    if (isWin(s.sr)) s.sr.removeEventListener('resize', s);
    s.sr = null;
  }
  s.so?.disconnect();
  s.so = null;
  s.io?.disconnect();
  s.io = null;
  s.el.removeEventListener('focusin', s);
  s.el.removeEventListener('focusout', s);
  s.el.removeEventListener('compositionstart', s);
  s.el.removeEventListener('compositionend', s);
  s.el.removeEventListener('toggle', s, true);
}

function scheduleScroll(s: VState): void {
  if (s.dis || s.sus) return;
  if (s.prog) { s.prog = false; return; }
  if (s.io && !s.vis) { s.pend = true; return; }
  if (s.raf) return;
  const sched = typeof requestAnimationFrame === 'function'
    ? requestAnimationFrame
    : (fn: FrameRequestCallback) => setTimeout(() => fn(Date.now()), 0) as unknown as number;
  s.raf = sched(() => {
    s.raf = 0;
    if (s.dis || s.sus) return;
    const now = typeof performance !== 'undefined' ? performance.now() : Date.now();
    const cur = relTop(s);
    const dt = Math.max(1, now - s.lts);
    s.vel = dt < 200 ? ((cur - s.lst) / dt) * 8.33 : 0;
    s.lst = cur;
    s.lts = now;
    if (s.p.an === ANCHOR_END) {
      const maxS = Math.max(0, Math.min(totalPx(s), SAFE_NATIVE_EXTENT_PX) - s.vh);
      s.pin = (maxS - cur) <= 2;
    }
    reconcileViewport(s, false);
  });
}

function readItems(s: VState): readonly unknown[] {
  const v = s.h.$resolveValue(s.b.collection, s.b.scope);
  return Array.isArray(v) ? v : EMPTY;
}

function resolveTotal(s: VState, items: readonly unknown[], seedTotal?: number): number {
  if (s.p.ct) {
    const v = s.h.$resolveValue(s.p.ct, s.b.scope);
    if (v !== undefined) return resolveNonNegativeInt(v, items.length);
    if (seedTotal !== undefined) return seedTotal;
  }
  return items.length;
}

function resolveStart(s: VState, fallback: number, tot: number): number {
  if (!s.p.st) return 0;
  const v = s.h.$resolveValue(s.p.st, s.b.scope);
  return Math.min(v !== undefined ? resolveNonNegativeInt(v, fallback) : fallback, tot);
}

function hasItem(s: VState, g: number): boolean {
  if (g < 0 || g >= s.tot) return false;
  const l = s.sp ? g - s.ds : g;
  return l >= 0 && l < s.items.length;
}

function itemAt(s: VState, g: number): unknown {
  return s.items[s.sp ? g - s.ds : g];
}

function findKey(s: VState, key: RepeatKey, items: readonly unknown[]): number {
  for (let i = 0; i < items.length; i++) {
    if (extractItemKey(items[i], s.kp, i) === key) return i;
  }
  return -1;
}

function rowsSnap(s: VState): RenderedRow[] {
  const arr = new Array<RenderedRow>(s.rows.size);
  let i = 0;
  for (const r of s.rows.values()) arr[i++] = r;
  return arr;
}

function syncInstances(s: VState): void {
  const arr = new Array<TemplateInstance>(s.rows.size);
  let i = 0;
  for (const r of s.rows.values()) arr[i++] = r.instance;
  s.b.instances = arr;
}

function acquireLease(s: VState, key: RepeatKey, i: number, f: boolean, c: boolean, p: boolean): void {
  const cur = s.le.get(key);
  if (cur) { cur.i = i; cur.f ||= f; cur.c ||= c; cur.p ||= p; return; }
  if (s.le.size >= MAX_INTERACTION_LEASES) {
    for (const [k, info] of s.le) {
      if (!info.f && !info.c) { s.le.delete(k); break; }
    }
  }
  if (s.le.size < MAX_INTERACTION_LEASES || f || c) s.le.set(key, { i, f, c, p });
}

function detectPreActivation(s: VState): void {
  const act = deepActiveElement(s.h.ownerDocument);
  for (const r of s.rows.values()) {
    if (!r.element) continue;
    const f = act !== null && containsAcrossShadow(r.element, act);
    const p = hasOpenPopoverOrDialog(r.element);
    if (f || p) acquireLease(s, r.key, r.index, f, false, p);
  }
}

function handleFocusIn(s: VState, e: Event): void {
  const t = e.target as Node | null;
  if (!t) return;
  for (const r of s.rows.values()) {
    if (r.element && containsAcrossShadow(r.element, t)) {
      acquireLease(s, r.key, r.index, true, false, hasOpenPopoverOrDialog(r.element));
      break;
    }
  }
}

function handleComp(s: VState, e: Event, active: boolean): void {
  const t = e.target as Node | null;
  if (!t) return;
  for (const r of s.rows.values()) {
    if (r.element && containsAcrossShadow(r.element, t)) {
      const cur = s.le.get(r.key);
      if (active) acquireLease(s, r.key, r.index, cur?.f ?? false, true, cur?.p ?? false);
      else if (cur) { cur.c = false; refreshLeases(s); }
      break;
    }
  }
}

function refreshLeases(s: VState): void {
  if (s.le.size === 0) return;
  const act = deepActiveElement(s.h.ownerDocument);
  for (const [k, info] of s.le) {
    const row = s.rows.get(info.i);
    const el = row?.key === k ? row.element : null;
    if (!el) { if (!info.c) s.le.delete(k); continue; }
    info.f = act !== null && containsAcrossShadow(el, act);
    info.p = hasOpenPopoverOrDialog(el);
    if (!info.f && !info.c && !info.p) s.le.delete(k);
  }
}

function reconcileLeasesOnData(s: VState, items: readonly unknown[], ds: number, tot: number): { key: RepeatKey; idx: number } | null {
  if (s.le.size === 0) return null;
  let del: { key: RepeatKey; idx: number } | null = null;
  for (const [k, info] of s.le) {
    const loc = findKey(s, k, items);
    if (loc >= 0) { info.i = s.sp ? ds + loc : loc; continue; }
    const covered = !s.sp || info.i >= tot || (info.i >= ds && info.i < ds + items.length);
    if (covered) {
      if (info.f && !del) del = { key: k, idx: info.i };
      s.le.delete(k);
    }
  }
  return del;
}

function recoverFocus(s: VState, deletedKey: RepeatKey, deletedIdx: number): void {
  const ti = s.tot === 0 ? -1 : Math.min(deletedIdx, s.tot - 1);
  let tk: RepeatKey | undefined;
  let el: Element | null = null;
  if (ti >= 0) {
    if (!s.rows.has(ti) && hasItem(s, ti)) void scrollToIdx(s, ti, { align: 'nearest', focus: false });
    const row = s.rows.get(ti);
    if (row) { tk = row.key; el = row.element; }
  }
  focusRowElement(el, s.el);
  const detail: VirtualFocusRecoveredDetail = { deletedKey, targetIndex: ti, ...(tk !== undefined ? { targetKey: tk } : {}) };
  const ev = new CustomEvent<VirtualFocusRecoveredDetail>('virtualfocusrecovered', {
    detail, bubbles: true, composed: true, cancelable: true,
  });
  if (s.h.dispatchEvent(ev)) {
    announcePolite(
      s.h.ownerDocument,
      ti >= 0 ? `Item removed. Focus moved to item ${ti + 1} of ${s.tot}.` : 'Item removed. List is empty.',
    );
  }
}

function findSticky(s: VState, before: number): number {
  const cond = s.p.sk;
  if (!cond) return -1;
  const resolver = s.h.$conditionResolver();
  const lim = Math.min(before, s.items.length);
  const probe: ScopeFrame = { name: s.b.itemVar, value: undefined, parent: s.b.scope, known: true };
  for (let i = lim - 1; i >= 0; i--) {
    probe.value = s.items[i];
    if (evaluateCondition(cond, resolver, probe)) return i;
  }
  return -1;
}

function dispatchRange(s: VState, start: number, end: number, os: number, oe: number): void {
  const detail: VirtualRangeDetail = { start, end, overscanStart: os, overscanEnd: oe, total: s.tot };
  const ev = new CustomEvent<VirtualRangeDetail>('virtual-range', { detail });
  if (s.p.rh) {
    const [fnName, specs] = s.p.rh;
    const fn = (s.h as unknown as Record<string, unknown>)[fnName];
    if (typeof fn === 'function') fn.apply(s.h, evalArgs(s.h, specs, s.b.scope, ev));
  }
  s.h.dispatchEvent(ev);
}

function maybeDispatchRange(s: VState, vs: number, ve: number, os: number, oe: number): void {
  const k = `${os}:${oe}:${s.tot}`;
  if (k === s.lrk) return;
  s.lrk = k;
  dispatchRange(s, vs, ve, os, oe);
}

function evalArgs(h: VirtualHostElement, specs: CompiledEventArgs, scope: ScopeFrame | undefined, ev: Event): unknown[] {
  const out = new Array<unknown>(specs.length);
  for (let i = 0; i < specs.length; i++) {
    const a = specs[i];
    out[i] = a[0] === 'e' ? ev : a[0] === 'p' ? h.$resolveValue(a[1], scope) : a[0] === 'b' ? a[1] === 1 : a[0] === 'z' ? null : a[1];
  }
  return out;
}

function applySpacers(s: VState, startPx: number, endPx: number, totPx: number, rf: RailFrameResult | null): void {
  if (s.rl && totPx > SAFE_NATIVE_EXTENT_PX) {
    const ps = s.rl.toPhysicalOffset(startPx);
    const pe = Math.max(ps, s.rl.toPhysicalOffset(endPx));
    setSpacerHeight(s.ss, s.p, ps);
    setSpacerHeight(s.es, s.p, Math.max(0, SAFE_NATIVE_EXTENT_PX - pe));
    if (rf?.rebased) writeTop(s, rf.physicalScrollTop);
    return;
  }
  const cTot = Math.min(totPx, SAFE_NATIVE_EXTENT_PX);
  const top = Math.min(startPx, cTot);
  setSpacerHeight(s.ss, s.p, top);
  setSpacerHeight(s.es, s.p, Math.max(0, cTot - Math.max(top, endPx)));
}

function reconcileViewport(s: VState, force: boolean, dataChanged = false): void {
  if (s.dis || s.sus) return;
  if (s.le.size > 0) refreshLeases(s);
  const tot = s.tot;
  const vh = s.vh;
  const totPx = totalPx(s);
  const phys = relTop(s);
  syncTableRowCount(s);

  if (totPx > SAFE_NATIVE_EXTENT_PX && !s.rl && (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)) {
    warnOnce('r', `[WebUI] <${s.h.localName}> extent exceeds ${SAFE_NATIVE_EXTENT_PX}px without '@microsoft/webui-framework/virtual/rail.js'. Clamping physical spacer height.`);
  }

  let oLead: number;
  let oTrail: number;
  if (s.p.ov !== undefined) {
    oLead = oTrail = Math.min(MAX_EXPLICIT_OVERSCAN, Math.max(0, s.p.ov));
  } else {
    oLead = Math.min(MAX_VELOCITY_LEADING_OVERSCAN, Math.max(DEFAULT_REST_OVERSCAN, Math.ceil(DEFAULT_REST_OVERSCAN + (Math.abs(s.vel) / Math.max(1, s.rsPx)) * 3)));
    oTrail = DEFAULT_REST_OVERSCAN;
  }
  const oBef = s.vel >= 0 ? oTrail : oLead;
  const oAft = s.vel >= 0 ? oLead : oTrail;

  let logTop = phys;
  let rf: RailFrameResult | null = null;
  if (s.rl && totPx > SAFE_NATIVE_EXTENT_PX) {
    rf = s.rl.beginFrame(phys, vh, totPx);
    logTop = rf.logicalScrollTop;
  }

  if (s.gr && gridStrategy) {
    const tc = totalCols(s);
    const gw = gridStrategy.computeWindow(s.p, s.rsPx, s.csPx, tot, tc, logTop, vh, relLeft(s), s.vw, s.rtl, oBef, oAft);
    if (!force && !dataChanged && !rf?.rebased && s.le.size === 0 && s.lgw && gw.rowStart === s.lgw.rowStart && gw.rowEnd === s.lgw.rowEnd && gw.colStart === s.lgw.colStart && gw.colEnd === s.lgw.colEnd) return;
    s.lgw = gw;
    s.ws = gw.rowStart * tc;
    s.we = Math.min(tot, gw.rowEnd * tc);
    if (s.sp) maybeDispatchRange(s, s.ws, s.we, s.ws, s.we);
    const [bStart, bEnd] = gridStrategy.reconcile(
      s.h, s.b, s.p, s.rsPx, s.csPx, s.el, s.ss, s.es, s.gs,
      s.items, s.ds, tot, tc, gw, s.rows, s.gw,
      new Set(s.le.keys()), dataChanged, s.am, s.ac,
    );
    applySpacers(s, bStart, bEnd, totPx, rf);
    syncInstances(s);
    return;
  }

  let vs = 0; let ve = 0; let rs = 0; let re = 0;
  if (tot > 0) {
    vs = idxAt(s, logTop);
    ve = Math.min(tot, idxAt(s, logTop + vh) + 1);
    rs = Math.max(0, vs - oBef);
    re = Math.min(tot, ve + oAft);
  }
  s.ai = vs;
  s.ao = offOf(s, vs);
  if (hasItem(s, vs)) s.ak = extractItemKey(itemAt(s, vs), s.kp, vs);

  if (s.sp && tot > 0) maybeDispatchRange(s, vs, ve, rs, re);
  if (!force && !rf?.rebased && rs === s.ws && re === s.we && s.le.size === 0) return;

  reconcile1D(s, rs, re, tot, totPx, rf);
}

function reconcile1D(s: VState, rs: number, re: number, tot: number, totPx: number, rf: RailFrameResult | null): void {
  const hasSt = (s.p.fl & FLAG_HAS_STICKY) !== 0 && s.p.sk !== undefined;
  const abv: number[] = [];
  const blw: number[] = [];
  const lSet = new Set<number>();

  for (const [k, info] of s.le) {
    let idx = info.i;
    if (!(hasItem(s, idx) && extractItemKey(itemAt(s, idx), s.kp, idx) === k)) {
      const loc = findKey(s, k, s.items);
      idx = loc >= 0 ? (s.sp ? s.ds + loc : loc) : (s.sp ? idx : -1);
    }
    if (idx < 0 || idx >= tot) continue;
    info.i = idx;
    lSet.add(idx);
    if (idx < rs) abv.push(idx);
    else if (idx >= re) blw.push(idx);
  }
  if (abv.length > 1) abv.sort((a, b) => a - b);
  if (blw.length > 1) blw.sort((a, b) => a - b);

  let sIdx = hasSt && !s.sp && rs > 0 ? findSticky(s, rs) : -1;
  if (sIdx >= 0 && lSet.has(sIdx)) sIdx = -1;

  const canReuse = pureFlatReuseEnabled && (s.p.fl & FLAG_PURE_FLAT_ROW) !== 0 && !hasSt && lSet.size === 0 && !s.sp && s.we > s.ws && re > rs;
  const pool: RenderedRow[] = [];
  const next = new Map<number, RenderedRow>();

  for (const [idx, row] of s.rows) {
    if ((idx >= rs && idx < re && hasItem(s, idx)) || lSet.has(idx)) next.set(idx, row);
    else if (canReuse) pool.push(row);
    else s.h.$removeInstance(row.instance);
  }

  let pc = 0;
  const ensure = (g: number): RenderedRow | null => {
    const ex = next.get(g);
    if (ex) return ex;
    if (!hasItem(s, g)) return null;
    const val = itemAt(s, g);
    const key = extractItemKey(val, s.kp, g);
    let row: RenderedRow;
    if (pc < pool.length) {
      row = pool[pc++];
      row.index = g;
      row.key = key;
      if (row.instance.scope) { row.instance.scope.value = val; row.instance.scope.known = true; }
      s.h.$updateInstance(row.instance);
      if (s.am < 0) row.element = firstRowElement(row.instance);
    } else {
      const scope: ScopeFrame = { name: s.b.itemVar, value: val, parent: s.b.scope, known: true };
      const inst = s.h.$createBlockInstance(s.b.blockIndex, scope, s.b.owner, s.el);
      if (!inst) return null;
      row = { index: g, key, instance: inst, element: firstRowElement(inst) };
    }
    rowAria(s, row, g);
    next.set(g, row);
    return row;
  };

  for (let i = 0; i < abv.length; i++) ensure(abv[i]);
  for (let i = rs; i < re; i++) ensure(i);
  for (let i = 0; i < blw.length; i++) ensure(blw[i]);
  while (pc < pool.length) s.h.$removeInstance(pool[pc++].instance);

  if (sIdx >= 0) {
    if (!s.st || s.st.index !== sIdx) {
      if (s.st) s.h.$removeInstance(s.st.instance);
      const sv = itemAt(s, sIdx);
      const inst = s.h.$createBlockInstance(s.b.blockIndex, { name: s.b.itemVar, value: sv, parent: s.b.scope, known: true }, s.b.owner, s.el);
      s.st = inst ? { index: sIdx, key: extractItemKey(sv, s.kp, sIdx), instance: inst, element: firstRowElement(inst) } : null;
      if (s.st) rowAria(s, s.st, sIdx);
    }
  } else if (s.st) {
    s.h.$removeInstance(s.st.instance);
    s.st = null;
  }

  // Prune departed sparse deviations BEFORE writing spacers so scroll anchor and
  // spacer heights stay atomically consistent within the same frame.
  if (s.me && s.sp) {
    const keepSet = new Set<number>(next.keys());
    if (s.st) keepSet.add(s.st.index);
    const pruneDelta = s.me.pruneSparse(keepSet, s.ai);
    if (pruneDelta !== 0) {
      if (!(s.pin && s.p.an === ANCHOR_END)) {
        const c = relTop(s);
        if (c > 0 || s.p.an === ANCHOR_END) writeTop(s, Math.max(0, c + pruneDelta));
      }
      totPx = totalPx(s);
    }
  }

  let cur: Node | null = s.b.start;
  moveNodeBefore(s.el, s.ss, cur ? cur.nextSibling : s.el.firstChild);
  cur = s.ss;

  let gu = 0;
  const gap = (px: number): Element => {
    let sp = s.gs[gu];
    if (!sp) { sp = createSpacerElement(s.h.ownerDocument, s.p, 'gap'); s.gs.push(sp); }
    gu++;
    setSpacerHeight(sp, s.p, px);
    return sp;
  };

  const aboveOrd: { i: number; r: RenderedRow }[] = [];
  for (let i = 0; i < abv.length; i++) {
    const r = next.get(abv[i]);
    if (r) aboveOrd.push({ i: abv[i], r });
  }
  if (s.st && s.st.index < rs) {
    aboveOrd.push({ i: s.st.index, r: s.st });
    aboveOrd.sort((a, b) => a.i - b.i);
  }

  let firstIdx = rs;
  if (aboveOrd.length > 0) {
    firstIdx = aboveOrd[0].i;
    for (let i = 0; i < aboveOrd.length; i++) {
      const e = aboveOrd[i];
      cur = moveInstanceAfter(cur, s.el, e.r.instance);
      const nxt = i + 1 < aboveOrd.length ? aboveOrd[i + 1].i : rs;
      const gPx = Math.max(0, offOf(s, nxt) - offOf(s, e.i + 1));
      if (gPx > 0) { const g = gap(gPx); moveNodeBefore(s.el, g, cur ? cur.nextSibling : null); cur = g; }
    }
  }

  for (let i = rs; i < re; i++) {
    const r = next.get(i);
    if (r) cur = moveInstanceAfter(cur, s.el, r.instance);
  }

  let lastEnd = re;
  if (blw.length > 0) {
    let pe = re;
    for (let i = 0; i < blw.length; i++) {
      const r = next.get(blw[i]);
      if (!r) continue;
      const gPx = Math.max(0, offOf(s, blw[i]) - offOf(s, pe));
      if (gPx > 0) { const g = gap(gPx); moveNodeBefore(s.el, g, cur ? cur.nextSibling : null); cur = g; }
      cur = moveInstanceAfter(cur, s.el, r.instance);
      pe = blw[i] + 1;
    }
    lastEnd = pe;
  }

  if (s.sg) { s.sg.remove(); s.sg = null; }
  while (s.gs.length > gu) s.gs.pop()!.remove();
  moveNodeBefore(s.el, s.es, cur ? cur.nextSibling : null);

  applySpacers(s, offOf(s, firstIdx), offOf(s, lastEnd), totPx, rf);
  s.rows = next;
  s.ws = rs;
  s.we = re;
  syncInstances(s);

  if (s.me) {
    s.me.syncObserved(s.h.ownerDocument, rowsSnap(s), (deltaAbove) => {
      if (s.dis || s.sus) return;
      if (s.pin && s.p.an === ANCHOR_END) { reconcileViewport(s, true); scrollToBottom(s); return; }
      const c = relTop(s);
      if (deltaAbove !== 0 && (c > 0 || s.p.an === ANCHOR_END)) writeTop(s, Math.max(0, c + deltaAbove));
      reconcileViewport(s, true);
    }, () => s.ai);
  }
}

function adoptSSR(
  s: VState,
  blockMeta: TemplateBlockMeta,
  marker: { start: Comment; items: Comment[]; end: Comment | null } | null,
  seed: VirtualSeedV1 | undefined,
  stale: Node[],
): void {
  const items = readItems(s);
  s.items = items;
  const tot = resolveTotal(s, items, seed?.total);
  const ds = resolveStart(s, seed?.start ?? 0, tot);
  s.tot = tot;
  s.ds = ds;
  s.me?.reset(tot, s.sp, s.rsPx);

  const anchor = s.b.start;
  const endMarker = marker?.end ?? null;
  if (endMarker) stale.push(endMarker);

  if (s.gr && gridStrategy && anchor) {
    [s.ss, s.es, s.rows, s.gw, s.lgw] = gridStrategy.adoptSSR(s.h, s.b, s.p, s.rsPx, s.csPx, seed, s.el, anchor, endMarker, blockMeta, items, stale, s.am, s.ac);
    syncInstances(s); attach(s); detectPreActivation(s); reconcileViewport(s, true, false);
    return;
  }

  let fStart: Element | null = null;
  let fEnd: Element | null = null;
  let sStart: Comment | null = null;
  let sEnd: Comment | null = null;
  let sGap: Element | null = null;

  if (anchor) {
    for (let c = anchor.nextSibling; c && c !== endMarker; c = c.nextSibling) {
      if (c.nodeType === 1) {
        const sp = (c as Element).getAttribute('data-wv-spacer');
        if (sp === 'start' || sp === 'grid-start') fStart = c as Element;
        else if (sp === 'end' || sp === 'grid-end') fEnd = c as Element;
        else if (sp === 'gap') sGap = c as Element;
      } else if (c.nodeType === 8) {
        const d = (c as Comment).data;
        if (d === 'wvs') sStart = c as Comment;
        else if (d === '/wvs') sEnd = c as Comment;
      }
    }
  }
  if (fStart) s.ss = fStart;
  if (fEnd) s.es = fEnd;

  if (sStart && sEnd && seed?.stickyIndex !== undefined) {
    const si = seed.stickyIndex;
    const ls = s.sp ? si - ds : si;
    const sv = ls >= 0 && ls < items.length ? items[ls] : undefined;
    const inst = s.h.$hydrate(s.el, blockMeta, { name: s.b.itemVar, value: sv, parent: s.b.scope, known: sv !== undefined }, sStart, sEnd);
    inst.parent = s.b.owner;
    s.st = { index: si, key: extractItemKey(sv, s.kp, si), instance: inst, element: firstRowElement(inst) };
    s.sg = sGap;
    stale.push(sStart, sEnd);
  }

  const im = marker?.items ?? [];
  const ssrStart = seed?.start ?? ds;
  for (let j = 0; j < im.length; j++) {
    const g = ssrStart + j;
    const l = s.sp ? g - ds : g;
    const has = l >= 0 && l < items.length;
    const val = has ? items[l] : undefined;
    if (!has) s.h.$hasUnknownScopes = true;
    const nextB: Node | null = j + 1 < im.length ? im[j + 1] : (fEnd ?? endMarker);
    const inst = s.h.$hydrate(s.el, blockMeta, { name: s.b.itemVar, value: val, parent: s.b.scope, known: has }, im[j], nextB);
    inst.parent = s.b.owner;
    const row: RenderedRow = { index: g, key: extractItemKey(val, s.kp, g), instance: inst, element: firstRowElement(inst) };
    rowAria(s, row, g);
    s.rows.set(g, row);
    stale.push(im[j]);
  }
  s.ws = ssrStart;
  s.we = ssrStart + im.length;

  if (anchor && anchor.parentNode === s.el) {
    if (!fStart) moveNodeBefore(s.el, s.ss, anchor.nextSibling);
    if (!fEnd) moveNodeBefore(s.el, s.es, endMarker && endMarker.parentNode === s.el ? endMarker : null);
  }
  syncInstances(s);
  attach(s);
  detectPreActivation(s);

  const cur = relTop(s);
  if (s.pin && cur <= 2) { reconcileViewport(s, true); scrollToBottom(s); }
  else { if (s.pin && cur > 2) s.pin = false; reconcileViewport(s, true); }
}

function syncData(s: VState): void {
  if (s.dis) return;
  const anchor = s.b.start;
  if (anchor && anchor.parentNode === s.el) {
    if (s.ss.parentNode !== s.el) moveNodeBefore(s.el, s.ss, anchor.nextSibling);
    if (s.es.parentNode !== s.el) moveNodeBefore(s.el, s.es, s.ss.nextSibling);
  }
  if (!s.sr && s.h.isConnected) attach(s);

  const items = readItems(s);
  const prevItems = s.items;
  const prevTot = s.tot;
  const prevAk = s.ak;
  const prevAi = s.ai;
  const prevAo = s.me && prevAi >= 0 ? s.me.offsetOf(prevAi) : s.ao;

  s.items = items;
  const tot = resolveTotal(s, items);
  const ds = resolveStart(s, 0, tot);
  s.tot = tot;
  s.ds = ds;

  const del = reconcileLeasesOnData(s, items, ds, tot);

  if (s.me) {
    if (!s.sp && (tot !== prevTot || items !== prevItems)) {
      s.me.reset(tot, false, s.rsPx, prevItems, items, s.kp);
    } else if (s.sp && tot !== prevTot) {
      s.me.reset(tot, true, s.rsPx);
    }
  }

  let shiftPx = 0;
  if (!s.sp && !s.gr && prevAk !== undefined && prevAi >= 0 && items !== prevItems) {
    const ni = findKey(s, prevAk, items);
    if (ni >= 0) {
      if (s.me) shiftPx = s.me.offsetOf(ni) - prevAo;
      else if (ni !== prevAi) shiftPx = (ni - prevAi) * s.rsPx;
      s.ai = ni;
    }
  }

  if (!s.gr && s.rows.size > 0) {
    const byKey = new Map<RepeatKey, RenderedRow>();
    for (const r of s.rows.values()) byKey.set(r.key, r);
    const remapped = new Map<number, RenderedRow>();
    for (let i = 0; i < items.length && byKey.size > 0; i++) {
      const g = s.sp ? ds + i : i;
      if (g >= tot) break;
      const key = extractItemKey(items[i], s.kp, g);
      const ex = byKey.get(key);
      if (ex) {
        byKey.delete(key);
        ex.index = g;
        if (ex.instance.scope) { ex.instance.scope.value = items[i]; ex.instance.scope.known = true; }
        s.h.$updateInstance(ex.instance);
        if (s.am < 0) ex.element = firstRowElement(ex.instance);
        rowAria(s, ex, g);
        remapped.set(g, ex);
      }
    }
    for (const [k, r] of byKey) {
      if (s.sp && s.le.has(k)) remapped.set(r.index, r);
      else s.h.$removeInstance(r.instance);
    }
    s.rows = remapped;
  }

  if (s.pin && s.p.an === ANCHOR_END) {
    reconcileViewport(s, true, true);
    scrollToBottom(s);
  } else {
    if (shiftPx !== 0 && !s.pin) {
      const c = relTop(s);
      if (c > 0 || s.p.an === ANCHOR_END) writeTop(s, Math.max(0, c + shiftPx));
    }
    reconcileViewport(s, true, true);
  }

  if (del) recoverFocus(s, del.key, del.idx);
  if (s.sw && hasItem(s, s.sw.i)) {
    const w = s.sw;
    s.sw = null;
    reconcileViewport(s, true, false);
    w.r(true);
  }
}

async function scrollToIdx(s: VState, index: number, opts: VirtualScrollToOptions = {}): Promise<boolean> {
  if (s.dis || s.tot <= 0) return false;
  s.vis = true;
  s.pend = false;
  const ci = Math.max(0, Math.min(s.tot - 1, Math.floor(index)));
  const align = opts.align ?? 'nearest';
  const behavior = opts.behavior ?? 'auto';

  if (s.p.an === ANCHOR_END) s.pin = ci === s.tot - 1;

  const vh = s.vh;
  const tOff = s.gr ? Math.floor(ci / totalCols(s)) * s.rsPx : offOf(s, ci);
  const rSz = s.gr ? s.rsPx : sizeOf(s, ci);
  const tot = totalPx(s);
  const maxS = Math.max(0, tot - vh);
  const curL = logicalTop(s);

  let nxt = curL;
  if (align === 'start') nxt = tOff;
  else if (align === 'end') nxt = tOff + rSz - vh;
  else if (align === 'center') nxt = tOff - (vh - rSz) / 2;
  else if (tOff < curL) nxt = tOff;
  else if (tOff + rSz > curL + vh) nxt = tOff + rSz - vh;
  nxt = Math.max(0, Math.min(maxS, nxt));

  if (s.rl && tot > SAFE_NATIVE_EXTENT_PX) {
    writeTop(s, s.rl.scrollToLogical(nxt, vh, tot, tOff, tOff + rSz).physicalScrollTop, behavior);
  } else {
    writeTop(s, nxt, behavior);
  }

  if (s.gr && s.p.cs) {
    const tc = totalCols(s);
    const colOff = (ci % tc) * s.csPx;
    const vw = s.vw;
    const cl = Math.abs(relLeft(s));
    if (colOff < cl || colOff + s.csPx > cl + vw) {
      writeLeft(s, Math.max(0, colOff - Math.floor((vw - s.csPx) / 2)));
    }
  }

  reconcileViewport(s, true);

  if (s.sp && !hasItem(s, ci)) {
    dispatchRange(s, ci, Math.min(s.tot, ci + 40), ci, Math.min(s.tot, ci + 40));
    const ok = await new Promise<boolean>((r) => {
      if (s.sw) s.sw.r(false);
      s.sw = { i: ci, r };
    });
    if (!ok || s.dis) return false;
  }

  await s.h.$whenRendered();

  if (s.me && !s.dis) {
    const ref = offOf(s, ci);
    if (Math.abs(ref - tOff) > 1) {
      writeTop(s, Math.max(0, Math.min(Math.max(0, totalPx(s) - vh), ref)));
      reconcileViewport(s, true);
      await s.h.$whenRendered();
    }
  }

  if (opts.focus) focusRowElement(s.rows.get(ci)?.element ?? null, s.el);
  return s.rows.has(ci);
}

async function scrollToKey(s: VState, key: RepeatKey, opts?: VirtualScrollToOptions): Promise<boolean> {
  if (s.dis) return false;
  for (const r of s.rows.values()) if (r.key === key) return scrollToIdx(s, r.index, opts);
  const loc = findKey(s, key, s.items);
  return loc >= 0 ? scrollToIdx(s, s.sp ? s.ds + loc : loc, opts) : false;
}

function disposeState(s: VState): void {
  if (s.dis) return;
  s.dis = true;
  if (s.sw) { s.sw.r(false); s.sw = null; }
  detach(s);
  s.me?.dispose();
  s.me = null;
  if (s.gr && gridStrategy) gridStrategy.dispose(s.el, s.gw);
  s.rows.clear();
  s.le.clear();
  if (s.st) { s.h.$removeInstance(s.st.instance); s.st = null; }
  if (s.sg) { s.sg.remove(); s.sg = null; }
  s.pr?.remove(); s.pr = null;
  for (let i = 0; i < s.gs.length; i++) s.gs[i].remove();
  s.gs.length = 0;
  s.ss.remove();
  s.es.remove();
  hostStates.get(s.h)?.delete(s);
  bindingStates.delete(s.b);
}

let installed = false;

function installVirtualRuntime(): void {
  if (installed) return;
  installed = true;

  const proto = TemplateElement.prototype as unknown as VirtualHostElement;
  proto.$virtualInstalled = 1;

  const origHydrate = proto.$hydrate;
  const origHydrateRepeats = proto.$hydrateRepeats;
  const origWire = proto.$wire;
  const origWireStructural = proto.$wireStructuralSlots;
  const origUpdateInstance = proto.$updateInstance;
  const origBuildPathIndex = proto.$buildPathIndex;
  const origDisposeInstance = proto.$disposeInstance;
  const origConnected = proto.connectedCallback;
  const origDisconnected = proto.disconnectedCallback;

  const metaStack: TemplateBlockMeta[] = [];

  proto.$hydrate = function (this: VirtualHostElement, ssrRoot, meta, scope, rs, re) {
    metaStack.push(meta);
    try { return origHydrate.call(this, ssrRoot, meta, scope, rs, re); }
    finally { metaStack.pop(); }
  };

  proto.$hydrateRepeats = function (this: VirtualHostElement, instance, repeats, context) {
    const plans = metaStack[metaStack.length - 1]?.vp;
    if (!plans || plans.length === 0) { origHydrateRepeats.call(this, instance, repeats, context); return; }

    const byIdx = new Map<number, VirtualPlanV1>();
    for (let i = 0; i < plans.length; i++) byIdx.set(plans[i].r, plans[i]);

    const ctx = context as {
      root: Node;
      index: { elements: readonly (Node | undefined)[]; repeats: { start: Comment; items: Comment[]; end: Comment | null }[] };
      stale: Node[];
    };
    const markers = ctx.index.repeats.length === repeats.length ? ctx.index.repeats : null;

    for (let i = 0; i < repeats.length; i++) {
      const plan = byIdx.get(i);
      if (!plan) {
        const tmp: TemplateInstance = { ...instance, repeats: new Array<RepeatBinding>(1) };
        origHydrateRepeats.call(this, tmp, [repeats[i]], { ...ctx, vp: undefined, index: { ...ctx.index, repeats: markers ? [markers[i]] : [] } });
        instance.repeats[i] = tmp.repeats[0];
        continue;
      }
      const [collection, itemVar, blockIndex, , keyPath] = repeats[i];
      const marker = markers ? markers[i] : null;
      const bm = this.$block(blockIndex, instance.fragment);
      const anchor = marker?.start ?? this.ownerDocument.createComment('');
      const el = (anchor.parentNode ?? ctx.root) as HTMLElement;
      const binding: RepeatBinding = {
        collection, itemVar, blockIndex, container: el, start: anchor,
        scope: instance.scope, owner: instance, instances: [], synced: true,
        fixed: (plan.fl & FLAG_PURE_FLAT_ROW) !== 0,
      };
      if (keyPath !== undefined) binding.keyState = { path: keyPath, warned: false, keys: [], nextKeys: [], map: new Map() };
      instance.repeats[i] = binding;

      if (bm && el.nodeType === 1) {
        const anc = Array.isArray(plan.sr)
          ? ((ctx.index.elements[plan.sr[0]] as HTMLElement | undefined) ?? null)
          : (typeof plan.sr === 'string' ? findEnclosingById(el, plan.sr) : null);
        const seed = consumeSeedById(readSeedId(anchor, marker?.end ?? null));
        adoptSSR(createState(this, binding, plan, el, anc), bm, marker, seed, ctx.stale);
      }
    }
  };

  proto.$wire = function (this: VirtualHostElement, root, meta, scope) {
    metaStack.push(meta);
    try { return origWire.call(this, root, meta, scope); }
    finally { metaStack.pop(); }
  };

  proto.$wireStructuralSlots = function (this: VirtualHostElement, instance, meta, elements, pending, count) {
    const res = origWireStructural.call(this, instance, meta, elements, pending, count);
    const plans = meta.vp;
    if (!plans || plans.length === 0) return res;
    for (let i = 0; i < plans.length; i++) {
      const plan = plans[i];
      const binding = instance.repeats[plan.r];
      if (!binding?.container || binding.container.nodeType !== 1) continue;
      const el = binding.container as HTMLElement;
      const anc = Array.isArray(plan.sr)
        ? ((elements[plan.sr[0]] as HTMLElement | undefined) ?? null)
        : (typeof plan.sr === 'string' ? findEnclosingById(el, plan.sr) : null);
      const st = createState(this, binding, plan, el, anc);
      queueMicrotask(() => { if (!st.dis && this.isConnected) syncData(st); });
    }
    return res;
  };

  proto.$updateInstance = function (this: VirtualHostElement, bindings, requireKnown) {
    const reps = bindings.repeats;
    let hasV = false;
    for (let i = 0; i < reps.length; i++) if (bindingStates.has(reps[i])) { hasV = true; break; }
    if (!hasV) { origUpdateInstance.call(this, bindings, requireKnown); return; }
    const ord: RepeatBinding[] = [];
    const virt: VState[] = [];
    for (let i = 0; i < reps.length; i++) {
      const st = bindingStates.get(reps[i]);
      if (st) virt.push(st); else ord.push(reps[i]);
    }
    origUpdateInstance.call(this, { texts: bindings.texts, attrs: bindings.attrs, conds: bindings.conds, repeats: ord }, requireKnown);
    for (let i = 0; i < virt.length; i++) syncData(virt[i]);
  };

  proto.$buildPathIndex = function (this: VirtualHostElement) {
    origBuildPathIndex.call(this);
    const states = hostStates.get(this);
    if (!states || states.size === 0 || !this.$pathIndex || typeof this.$pathIndex === 'string') return;
    const idx = this.$pathIndex;
    const obs = this.$observableNames();
    const bind = (path: string | undefined, rep: RepeatBinding): void => {
      if (!path) return;
      const dot = path.indexOf('.');
      const root = dot < 0 ? path : path.slice(0, dot);
      if (obs.has(root) || this.$usesTemplateState(root)) {
        let e = idx.get(root);
        if (!e) { e = { texts: [], attrs: [], conds: [], repeats: [] }; idx.set(root, e); }
        if (!e.repeats.includes(rep)) e.repeats = [...e.repeats, rep];
      } else {
        let wc = this.$wildcardBindings;
        if (!wc) { wc = { texts: [], attrs: [], conds: [], repeats: [] }; this.$wildcardBindings = wc; }
        if (!wc.repeats.includes(rep)) wc.repeats = [...wc.repeats, rep];
      }
    };
    for (const s of states) {
      bind(s.p.ct, s.b);
      bind(s.p.st, s.b);
      if (typeof s.p.cp === 'string') bind(s.p.cp, s.b);
    }
  };

  proto.$disposeInstance = function (this: VirtualHostElement, root, removeNodes, retain) {
    const stack: TemplateInstance[] = [root];
    while (stack.length > 0) {
      const inst = stack.pop()!;
      for (let i = 0; i < inst.repeats.length; i++) {
        const st = bindingStates.get(inst.repeats[i]);
        if (st) disposeState(st);
        else for (let j = 0; j < inst.repeats[i].instances.length; j++) stack.push(inst.repeats[i].instances[j]);
      }
      for (let i = 0; i < inst.conds.length; i++) if (inst.conds[i].instance) stack.push(inst.conds[i].instance!);
    }
    origDisposeInstance.call(this, root, removeNodes, retain);
  };

  proto.connectedCallback = function (this: VirtualHostElement) {
    origConnected.call(this);
    const states = hostStates.get(this);
    if (states) {
      for (const s of states) {
        if (s.sus && !s.dis) {
          s.sus = false;
          attach(s);
          if (s.sv > 0) writeTop(s, s.sv);
          reconcileViewport(s, true);
        }
      }
    }
  };

  proto.disconnectedCallback = function (this: VirtualHostElement) {
    const states = hostStates.get(this);
    if (states) {
      for (const s of states) {
        if (!s.sus && !s.dis) { s.sus = true; s.sv = logicalTop(s); detach(s); }
      }
    }
    origDisconnected.call(this);
  };

  const resolveTarget = (host: VirtualHostElement, target?: number | Element): VState | undefined => {
    const states = hostStates.get(host);
    if (!states || states.size === 0) return undefined;
    if (target === undefined) return states.values().next().value;
    if (typeof target === 'number') {
      let idx = 0;
      for (const s of states) {
        if (idx === target) return s;
        idx++;
      }
      return undefined;
    }
    for (const s of states) {
      if (s.el === target || s.anc === target) return s;
    }
    return undefined;
  };

  proto.$scrollToIndex = function (this: VirtualHostElement, index, opts) {
    const target = resolveTarget(this, opts?.target);
    return target ? scrollToIdx(target, index, opts) : Promise.resolve(false);
  };

  proto.$scrollToKey = function (this: VirtualHostElement, key, opts) {
    const target = resolveTarget(this, opts?.target);
    return target ? scrollToKey(target, key, opts) : Promise.resolve(false);
  };
}

installVirtualRuntime();
