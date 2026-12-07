// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in 1D fixed-pitch virtualizer kernel (`@microsoft/webui-framework/virtual/fixed.js`).
 *
 * Uses module-local free functions and a compact state record so minifiers
 * mangle every internal symbol and minimize parsed/compiled JS memory in V8.
 */

import { createRepeatKeyState } from '../element/diff.js';
import type {
  RepeatBinding,
  RepeatKey,
  ScopeFrame,
  TemplateInstance,
} from '../element/types.js';
import { evaluateCondition } from '../template-conditions.js';
import { TemplateElement } from '../template-element.js';
import type {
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
  findEnclosingById,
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
const { abs, max, min } = Math;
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
  d: Document;
  b: RepeatBinding;
  p: VirtualPlanV1;
  el: HTMLElement;
  anc: HTMLElement | null;
  sr: HTMLElement | Window | null;
  sp: boolean;
  gr: boolean;
  am: number;
  ac: number;
  tb: HTMLTableElement | null;
  th: number;
  kp: string | undefined;
  rs: number;
  cs: number;
  vh: number;
  vw: number;
  cw: number;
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
  sc: ((ok: boolean) => void) | null;
  sa: boolean;
  sj: number;
  sv: number;
  psv: number;
}

const UNIT_PX: Record<string, number> = {
  rem: 16, em: 16, pc: 16, lh: 24, rlh: 24,
  pt: 1.33, in: 96, cm: 37.8, mm: 3.78, q: 0.945,
};

function estimateUnitPx(val: number, unit: string | undefined, vh: number, vw: number): number {
  if (!unit) return val;
  const fixed = UNIT_PX[unit];
  if (fixed) return val * fixed;
  const basis = unit === 'vmin' ? min(vh, vw)
    : unit === 'vmax' ? max(vh, vw)
    : unit.endsWith('vh') || unit === 'vb' ? vh
    : unit.endsWith('vw') || unit === 'vi' ? vw : 1000;
  return (val * basis) / 100;
}

function initPitch(s: VState): void {
  s.rs = max(1, estimateUnitPx(s.p.rs, s.p.ru, s.vh, s.vw));
  s.cs = max(1, estimateUnitPx(s.p.cs ?? s.p.rs, s.p.cu ?? s.p.ru, s.vh, s.vw));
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
  else if (t === 'scrollend') this.sc?.(true);
  else if (t === 'resize') { refreshViewport(this); refreshOrigin(this); scheduleScroll(this); }
  else if (t === 'wheel' || t === 'keydown' || t === 'touchstart') {
    if (this.rl && t !== 'touchstart') { this.rl.lastInputKind = 0; this.rl.setThumbDragging(false); }
    if (this.sa) cancelJump(this);
  } else if (t === 'pointerdown') {
    if ((this.rl || this.sa) && isOnVerticalScrollbar(this, e as PointerEvent)) {
      this.rl?.setThumbDragging(true);
      if (this.sa) cancelJump(this);
    }
  } else if (t === 'pointerup' || t === 'pointercancel') {
    this.rl?.setThumbDragging(false);
  } else if (t === 'focusin' || t === 'compositionstart' || t === 'compositionend') {
    const r = findRowByNode(this, e.target as Node | null);
    if (r?.element) {
      if (t === 'compositionend') {
        const c = this.le.get(r.key);
        if (c) { c.c = false; refreshLeases(this); }
      } else {
        const f = t === 'focusin';
        acquireLease(this, r.key, r.index, f, !f, f && hasOpenPopoverOrDialog(r.element));
      }
    }
  } else if (t === 'focusout' || t === 'toggle') refreshLeases(this);
}

function resolveTableMeta(s: VState): void {
  if (s.p.ck !== CONTAINER_TABLE_BODY || s.th >= 0) return;
  const tb = s.el.closest('table') as HTMLTableElement | null;
  if (!tb) return;
  let th = 0;
  for (let c = tb.firstElementChild; c; c = c.nextElementSibling) {
    if (c.localName === 'thead') th += (c as HTMLTableSectionElement).rows.length;
  }
  s.th = th;
  if (!tb.hasAttribute('aria-rowcount')) s.tb = tb;
}

function syncTableRowCount(s: VState): void {
  if (!s.tb || s.tot <= 0) return;
  const val = String(s.th + s.tot);
  if (s.tb.getAttribute('aria-rowcount') !== val) s.tb.setAttribute('aria-rowcount', val);
}

function rowAria(s: VState, r: RenderedRow, g: number): void {
  setRowAriaPosition(r.element, g, s.tot, s.p.ck === CONTAINER_LIST, resolveInstanceAriaPosMask(s.h, r.instance, s.am, s.b.owner.fragment), s.th);
}

function updateRow(s: VState, r: RenderedRow, g: number, val: unknown, key: RepeatKey): void {
  r.index = g;
  r.key = key;
  if (r.instance.scope) { r.instance.scope.value = val; r.instance.scope.known = true; }
  s.h.$updateInstance(r.instance);
  if (s.am < 0) r.element = firstRowElement(r.instance);
  rowAria(s, r, g);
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
  const ac = (el.hasAttribute('aria-rowcount') ? 1 : 0) | (el.hasAttribute('aria-colcount') ? 2 : 0);
  const s: VState = {
    h: host, d: doc, b: binding, p: plan, el, anc, sr: null,
    sp, gr,
    am: detectAuthoredAriaPosMask(host.$block(binding.blockIndex, binding.owner.fragment), true),
    ac, tb: null, th: -1,
    kp: binding.keyState?.path,
    rs: 1, cs: 1, vh: 600, vw: 800, cw: 0, rtl: false, vis: true, pend: false, pr: null,
    ss: createSpacerElement(doc, plan, gr ? 'grid-start' : 'start'),
    es: createSpacerElement(doc, plan, gr ? 'grid-end' : 'end'),
    gs: [], rows: new Map(), gw: new Map(), le: new Map(),
    st: null, me: null, rl: railFactory ? railFactory.create() : null,
    ws: 0, we: 0, lgw: null, tot: 0, ds: 0, items: EMPTY,
    ak: undefined, ai: -1, ao: 0, pin: plan.an === ANCHOR_END, prog: false,
    oy: 0, ox: 0, lst: 0, lts: 0, vel: 0, lrk: '', raf: 0,
    sus: false, dis: false, so: null, io: null, sw: null, sc: null, sa: false, sj: 0, sv: 0, psv: 0,
    handleEvent: handleVirtualEvent,
  };
  initPitch(s);
  if (plan.m === MODE_MEASURED) {
    if (measuredFactory) s.me = measuredFactory.create(s.rs, sp);
    else if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnOnce('m', `[WebUI] <${host.localName}> uses virtual-estimate-size without '@microsoft/webui-framework/virtual/measured.js'.`);
    }
  }
  if (gr && !gridStrategy && (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__)) {
    warnOnce('g', `[WebUI] <${host.localName}> uses virtual-column-size without '@microsoft/webui-framework/virtual/grid.js'.`);
  }
  resolveTableMeta(s);
  let set = hostStates.get(host);
  if (!set) hostStates.set(host, set = new Set());
  set.add(s);
  bindingStates.set(binding, s);
  return s;
}

function isWin(r: HTMLElement | Window): r is Window {
  return typeof (r as Window).scrollY === 'number';
}

/** Refresh cached viewport dimensions and RTL direction (called on attach/resize, never on scroll). */
function refreshViewport(s: VState): void {
  const doc = s.d;
  const win = doc.defaultView;
  s.rtl = win?.getComputedStyle?.(s.el).direction === 'rtl';
  const winH = win?.innerHeight || doc.documentElement.clientHeight || 600;
  const winW = win?.innerWidth || doc.documentElement.clientWidth || 800;
  const r = s.sr;
  if (!r || isWin(r)) { s.vh = winH; s.vw = winW; return; }
  const ch = r.clientHeight;
  const cw = r.clientWidth;
  s.vh = !ch || (ch > winH && r.scrollHeight <= ch + 2) ? winH : ch;
  s.vw = !cw || (cw > winW && r.scrollWidth <= cw + 2) ? winW : cw;
}

function updateOriginFromRects(s: VState, cr: DOMRectReadOnly, rr: DOMRectReadOnly | null): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  const w = isWin(r);
  if (!w && !rr) return;
  const sx = scrollPos(r, true);
  s.oy = max(0, cr.top - (w ? 0 : rr!.top) + scrollPos(r));
  s.ox = s.rtl
    ? max(0, ((rr ? rr.right : s.vw) - cr.right) - sx)
    : max(0, cr.left - (w ? 0 : rr!.left) + sx);
}

function refreshOrigin(s: VState): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  updateOriginFromRects(s, s.el.getBoundingClientRect(), isWin(r) ? null : r.getBoundingClientRect());
}

function scrollPos(r: HTMLElement | Window, x?: boolean): number {
  return isWin(r) ? (x ? r.scrollX : r.scrollY) : (x ? r.scrollLeft : r.scrollTop);
}

function relTop(s: VState): number {
  return s.sr ? max(0, scrollPos(s.sr) - s.oy) : 0;
}

function relLeft(s: VState): number {
  if (!s.sr) return 0;
  const raw = scrollPos(s.sr, true);
  return s.rtl ? min(0, raw + s.ox) : max(0, raw - s.ox);
}

function shiftScroll(s: VState, delta: number): void {
  const c = relTop(s);
  if (delta !== 0 && (c > 0 || s.p.an === ANCHOR_END)) writeTop(s, max(0, c + delta));
}

function writeTop(s: VState, val: number, behavior: ScrollBehavior = 'instant', left?: number): boolean {
  const r = s.sr;
  if (!r) return false;
  const doc = s.d;
  const top = max(0, s.oy + val);
  const lx = left !== undefined ? (s.rtl ? -max(0, s.ox + left) : max(0, s.ox + left)) : undefined;
  const canTo = typeof r.scrollTo === 'function';
  const smooth = (behavior === 'smooth' && canTo)
    || (behavior === 'auto' && doc.defaultView?.getComputedStyle?.(isWin(r) ? doc.documentElement : r)?.scrollBehavior === 'smooth');
  if (!smooth) {
    s.prog = true;
    s.lst = val;
    queueMicrotask(() => { s.prog = false; });
  }
  if (canTo) {
    r.scrollTo(lx !== undefined ? { top, left: lx, behavior } : { top, behavior });
  } else if (!isWin(r)) {
    r.scrollTop = top;
    if (lx !== undefined) r.scrollLeft = lx;
  }
  return smooth;
}

function rAF(fn: FrameRequestCallback): number {
  return typeof requestAnimationFrame === 'function'
    ? requestAnimationFrame(fn)
    : setTimeout(() => fn(Date.now()), 0) as unknown as number;
}

function cAF(id: number): void {
  if (id) (typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout)(id);
}

function waitSmoothScroll(
  s: VState,
  r: HTMLElement | Window,
  top: number,
  left?: number,
): Promise<boolean> {
  const d = isWin(r) ? s.d.documentElement : r;
  const gap = (cur: number, dst: number, lim: number): number =>
    abs(cur - min(dst, max(0, lim)));
  const near = (t: number): boolean =>
    gap(scrollPos(r), top, (d?.scrollHeight ?? 0) - s.vh) <= t
    && (left === undefined || gap(abs(scrollPos(r, true)), left, (d?.scrollWidth ?? 0) - s.vw) <= t);
  if (near(1.5)) return Promise.resolve(true);
  return new Promise<boolean>((resolve) => {
    let raf = 0; let ly = scrollPos(r); let lx = abs(scrollPos(r, true)); let idle = 0;
    const finish = (ok: boolean): void => {
      if (s.sc !== finish) return;
      s.sc = null; s.sa = false;
      cAF(raf);
      r.removeEventListener('scrollend', s);
      r.removeEventListener('touchstart', s);
      resolve(ok && near(4));
    };
    const tick = (): void => {
      raf = 0;
      if (s.sc !== finish) return;
      const y = scrollPos(r); const x = abs(scrollPos(r, true));
      if (abs(y - ly) < 0.5 && abs(x - lx) < 0.5) idle++;
      else { idle = 0; ly = y; lx = x; }
      if ((near(1.5) && idle >= 2) || idle >= 30) finish(true);
      else raf = rAF(tick);
    };
    s.sc = finish; s.sa = false;
    r.addEventListener('scrollend', s, PASSIVE);
    r.addEventListener('touchstart', s, PASSIVE);
    queueMicrotask(() => { if (s.sc === finish) s.sa = true; });
    raf = rAF(tick);
  });
}

function totalCols(s: VState): number {
  const cp = s.p.cp;
  if (typeof cp === 'number' && cp > 0) return cp;
  if (typeof cp === 'string') return max(1, resolveNonNegativeInt(s.h.$resolveValue(cp, s.b.scope), 1));
  return 1;
}

function offOf(s: VState, i: number): number {
  return s.me ? s.me.offsetOf(i) : i * s.rs;
}

function sizeOf(s: VState, i: number): number {
  return s.me ? s.me.sizeOf(i) : s.rs;
}

function totalPx(s: VState): number {
  if (s.gr) return Math.ceil(s.tot / totalCols(s)) * s.rs;
  return s.me ? s.me.totalSize() : s.tot * s.rs;
}

function idxAt(s: VState, y: number): number {
  if (s.tot <= 0) return 0;
  if (s.me) return s.me.indexAtOffset(y);
  const i = Math.floor(max(0, y) / s.rs);
  return i >= s.tot ? s.tot - 1 : i;
}

function logicalTop(s: VState, phys = relTop(s)): number {
  return s.rl && totalPx(s) > SAFE_NATIVE_EXTENT_PX ? s.rl.logicalOriginPx + phys : phys;
}

function scrollToBottom(s: VState): void {
  const tot = totalPx(s);
  const maxL = max(0, tot - s.vh);
  writeTop(s, s.rl && tot > SAFE_NATIVE_EXTENT_PX
    ? s.rl.scrollToLogical(maxL, s.vh, tot, maxL, tot).physicalScrollTop
    : max(0, min(tot, SAFE_NATIVE_EXTENT_PX) - s.vh));
}

function ensureProbe(s: VState): HTMLElement | null {
  if (!s.p.ru && !s.p.cu) return null;
  let pr = s.pr;
  if (!pr) {
    pr = s.d.createElement('span');
    pr.setAttribute('aria-hidden', 'true');
    pr.setAttribute('role', 'presentation');
    pr.setAttribute('data-wv-probe', '');
    // Measure 10x the authored CSS length via ResizeObserver for sub-pixel precision.
    pr.style.blockSize = s.p.ru ? `${s.p.rs * 10}${s.p.ru}` : '0px';
    pr.style.inlineSize = s.p.cu ? `${(s.p.cs ?? s.p.rs) * 10}${s.p.cu}` : '0px';
    s.pr = pr;
  }
  const host = s.p.ck === CONTAINER_TABLE_BODY ? s.ss.firstElementChild : s.ss;
  if (host && pr.parentNode !== host) host.appendChild(pr);
  return pr;
}

const PASSIVE = { passive: true } as const;
const ROOT_EVS = ['scroll', 'wheel', 'keydown', 'pointerdown'] as const;
const EL_EVS = ['focusin', 'focusout', 'compositionstart', 'compositionend'] as const;

function bindListeners(s: VState, r: HTMLElement | Window, on: boolean): void {
  const m = on ? 'addEventListener' : 'removeEventListener';
  const opt = on ? PASSIVE : undefined;
  for (const t of ROOT_EVS) r[m](t, s, opt);
  if (s.rl) {
    const win = s.d.defaultView ?? window;
    win[m]('pointerup', s, opt);
    win[m]('pointercancel', s, opt);
  }
  if (isWin(r)) r[m]('resize', s, opt);
  for (const t of EL_EVS) s.el[m](t, s);
  s.el[m]('toggle', s, true);
}

function attach(s: VState): void {
  ensureVirtualBaseCss(s.el);
  if (!s.anc && typeof s.p.sr === 'string') s.anc = findEnclosingById(s.el, s.p.sr);
  resolveTableMeta(s);
  const win = s.d.defaultView ?? window;
  const r: HTMLElement | Window = s.p.sr === 1 ? win : (s.anc ?? s.el);
  s.sr = r;
  refreshViewport(s);
  if (s.p.ru || s.p.cu) initPitch(s);
  refreshOrigin(s);
  bindListeners(s, r, true);

  const probe = ensureProbe(s);
  const t = isWin(r) ? s.d.body : r;
  if (typeof ResizeObserver === 'function') {
    s.so = new ResizeObserver((entries) => {
      if (s.dis || s.sus) return;
      let resized = false;
      let inv = false;
      for (const e of entries) {
        const b = e.borderBoxSize?.[0];
        const iw = b ? b.inlineSize : e.contentRect.width;
        const ih = b ? b.blockSize : e.contentRect.height;
        if (e.target === s.pr) {
          const nr = s.p.ru ? ih / 10 : 0;
          const nc = s.p.cu ? iw / 10 : 0;
          if (nr > 0 && abs(nr - s.rs) > 0.01) { s.rs = nr; inv = true; }
          if (nc > 0 && abs(nc - s.cs) > 0.01) { s.cs = nc; inv = true; }
        } else if (iw > 0 || ih > 0) {
          if (s.me && e.target === s.el && iw > 0) {
            if (s.cw > 0 && abs(iw - s.cw) > 1) inv = true;
            s.cw = iw;
          }
          resized = true;
        } else if (e.target === s.el && s.sr === s.el) {
          s.sv = s.lst || s.psv;
        }
      }
      const { vh, vw, oy } = s;
      if (resized) {
        refreshViewport(s);
        refreshOrigin(s);
        if (s.sr === s.el && s.sv > 0 && relTop(s) === 0) {
          writeTop(s, s.sv);
          if (relTop(s) > 0) { s.sv = 0; reconcileViewport(s, true); }
        }
      }
      if (inv) { s.me?.reset(s.tot, s.sp, s.rs); reconcileViewport(s, true); }
      else if (resized && (s.vh !== vh || s.vw !== vw || abs(s.oy - oy) > 0.5)) scheduleScroll(s);
    });
    const box = { box: 'border-box' as const };
    if (t) s.so.observe(t);
    if (s.me && s.el !== t) s.so.observe(s.el, box);
    if (probe) s.so.observe(probe, box);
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
}

function cancelJump(s: VState): void {
  s.sc?.(false);
  if (s.sw) { const w = s.sw; s.sw = null; w.r(false); }
}

function detach(s: VState): void {
  cancelJump(s);
  cAF(s.raf); s.raf = 0;
  s.me?.unobserve();
  if (s.sr) {
    bindListeners(s, s.sr, false);
    s.rl?.setThumbDragging(false);
    s.sr = null;
  }
  s.so?.disconnect();
  s.so = null;
  s.io?.disconnect();
  s.io = null;
}

function scheduleScroll(s: VState): void {
  if (s.dis || s.sus) return;
  if (s.prog) { s.prog = false; return; }
  if (s.io && !s.vis) { s.pend = true; return; }
  if (s.raf) return;
  s.raf = rAF((now) => {
    s.raf = 0;
    if (s.dis || s.sus) return;
    refreshOrigin(s);
    const cur = relTop(s);
    const dt = max(1, now - s.lts);
    s.vel = dt < 200 ? ((cur - s.lst) / dt) * 8.33 : 0;
    s.psv = cur === 0 && s.lst > 0 ? s.lst : 0;
    s.lst = cur;
    s.lts = now;
    if (s.p.an === ANCHOR_END) {
      const maxS = max(0, min(totalPx(s), SAFE_NATIVE_EXTENT_PX) - s.vh);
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
  return s.p.st ? min(resolveNonNegativeInt(s.h.$resolveValue(s.p.st, s.b.scope), fallback), tot) : 0;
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
  const act = deepActiveElement(s.d);
  for (const r of s.rows.values()) {
    const el = r.element;
    if (!el) continue;
    const f = act !== null && containsAcrossShadow(el, act);
    const p = hasOpenPopoverOrDialog(el);
    if (f || p) acquireLease(s, r.key, r.index, f, false, p);
  }
}

function findRowByNode(s: VState, t: Node | null): RenderedRow | undefined {
  if (!t) return undefined;
  for (const r of s.rows.values()) {
    if (r.element && containsAcrossShadow(r.element, t)) return r;
  }
  return undefined;
}

function refreshLeases(s: VState): void {
  if (s.le.size === 0) return;
  const act = deepActiveElement(s.d);
  for (const [k, info] of s.le) {
    const row = s.rows.get(info.i);
    const el = row?.key === k ? row.element : null;
    if (!el?.isConnected) { s.le.delete(k); continue; }
    info.f = act !== null && containsAcrossShadow(el, act);
    info.p = hasOpenPopoverOrDialog(el);
    if (!info.f && !info.c && !info.p) s.le.delete(k);
  }
}

function reconcileLeasesOnData(s: VState, items: readonly unknown[], ds: number, tot: number): { key: RepeatKey; idx: number } | null {
  let del: { key: RepeatKey; idx: number } | null = null;
  for (const [k, info] of s.le) {
    const loc = findKey(s, k, items);
    if (loc >= 0) { info.i = s.sp ? ds + loc : loc; continue; }
    if (!s.sp || info.i >= tot || (info.i >= ds && info.i < ds + items.length)) {
      if (info.f && !del) del = { key: k, idx: info.i };
      s.le.delete(k);
    }
  }
  return del;
}

function recoverFocus(s: VState, deletedKey: RepeatKey, deletedIdx: number): void {
  const ti = s.tot === 0 ? -1 : min(deletedIdx, s.tot - 1);
  if (ti >= 0 && !s.rows.has(ti) && hasItem(s, ti)) {
    void scrollToIdx(s, ti, { align: 'nearest', behavior: 'instant', focus: false });
  }
  const row = ti >= 0 ? s.rows.get(ti) : undefined;
  focusRowElement(row?.element ?? null, s.el);
  const detail: VirtualFocusRecoveredDetail & { targetKey?: RepeatKey } = { deletedKey, targetIndex: ti };
  if (row) detail.targetKey = row.key;
  const ev = new CustomEvent<VirtualFocusRecoveredDetail>('virtualfocusrecovered', {
    detail, bubbles: true, composed: true, cancelable: true,
  });
  if (s.h.dispatchEvent(ev)) {
    announcePolite(
      s.d,
      ti >= 0 ? `Item removed. Focus moved to item ${ti + 1} of ${s.tot}.` : 'Item removed. List is empty.',
    );
  }
}

function findSticky(s: VState, before: number): number {
  const cond = s.p.sk;
  if (!cond) return -1;
  const resolver = s.h.$conditionResolver();
  const lim = min(before, s.items.length);
  const probe: ScopeFrame = { name: s.b.itemVar, value: undefined, parent: s.b.scope, known: true };
  for (let i = lim - 1; i >= 0; i--) {
    probe.value = s.items[i];
    if (evaluateCondition(cond, resolver, probe)) return i;
  }
  return -1;
}

function dispatchRange(s: VState, start: number, end: number, os: number, oe: number): void {
  const ev = new CustomEvent<VirtualRangeDetail>('virtual-range', {
    detail: { start, end, overscanStart: os, overscanEnd: oe, total: s.tot },
  });
  if (s.p.rh) {
    const [fnName, specs] = s.p.rh;
    const fn = (s.h as unknown as Record<string, unknown>)[fnName];
    if (typeof fn === 'function') {
      fn.apply(s.h, specs.map((a) => (
        a[0] === 'e' ? ev : a[0] === 'p' ? s.h.$resolveValue(a[1], s.b.scope) : a[0] === 'b' ? a[1] === 1 : a[0] === 'z' ? null : a[1]
      )));
    }
  }
  s.h.dispatchEvent(ev);
}

function maybeDispatchRange(s: VState, vs: number, ve: number, os: number, oe: number): void {
  const k = `${os}:${oe}:${s.tot}`;
  if (k === s.lrk) return;
  s.lrk = k;
  dispatchRange(s, vs, ve, os, oe);
}

function applySpacers(s: VState, startPx: number, endPx: number, totPx: number, rf: RailFrameResult | null): void {
  const railed = s.rl && totPx > SAFE_NATIVE_EXTENT_PX;
  const lim = railed ? SAFE_NATIVE_EXTENT_PX : min(totPx, SAFE_NATIVE_EXTENT_PX);
  const top = railed ? s.rl!.toPhysicalOffset(startPx) : min(startPx, lim);
  setSpacerHeight(s.ss, s.p, top);
  setSpacerHeight(s.es, s.p, max(0, lim - max(top, railed ? s.rl!.toPhysicalOffset(endPx) : endPx)));
  if (railed && rf?.rebased) writeTop(s, rf.physicalScrollTop);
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

  const ov = s.p.ov;
  const oTrail = ov !== undefined ? min(MAX_EXPLICIT_OVERSCAN, max(0, ov)) : DEFAULT_REST_OVERSCAN;
  const oLead = ov !== undefined
    ? oTrail
    : min(MAX_VELOCITY_LEADING_OVERSCAN, Math.ceil(DEFAULT_REST_OVERSCAN + (abs(s.vel) / max(1, s.rs)) * 3));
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
    const gw = gridStrategy.computeWindow(s.p, s.rs, s.cs, tot, tc, logTop, vh, relLeft(s), s.vw, s.rtl, oBef, oAft);
    const prev = s.lgw;
    if (!force && !dataChanged && !rf?.rebased && s.le.size === 0 && prev && gw.rowStart === prev.rowStart && gw.rowEnd === prev.rowEnd && gw.colStart === prev.colStart && gw.colEnd === prev.colEnd) return;
    s.lgw = gw;
    s.ws = gw.rowStart * tc;
    s.we = min(tot, gw.rowEnd * tc);
    if (s.sp) maybeDispatchRange(s, s.ws, s.we, s.ws, s.we);
    const [bStart, bEnd] = gridStrategy.reconcile(
      s.h, s.b, s.p, s.rs, s.cs, s.el, s.ss, s.es, s.gs,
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
    ve = min(tot, idxAt(s, logTop + vh) + 1);
    rs = max(0, vs - oBef);
    re = min(tot, ve + oAft);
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
  const asc = (a: number, b: number): number => a - b;
  if (blw.length > 1) blw.sort(asc);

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

  const mount = (g: number, val: unknown): RenderedRow | null => {
    const inst = s.h.$createBlockInstance(s.b.blockIndex, { name: s.b.itemVar, value: val, parent: s.b.scope, known: true }, s.b.owner, s.el);
    if (!inst) return null;
    const r: RenderedRow = { index: g, key: extractItemKey(val, s.kp, g), instance: inst, element: firstRowElement(inst) };
    rowAria(s, r, g);
    return r;
  };

  let pc = 0;
  const ensure = (g: number): void => {
    if (next.has(g) || !hasItem(s, g)) return;
    const val = itemAt(s, g);
    let row: RenderedRow | null;
    if (pc < pool.length) {
      row = pool[pc++];
      updateRow(s, row, g, val, extractItemKey(val, s.kp, g));
    } else row = mount(g, val);
    if (row) next.set(g, row);
  };

  for (const idx of abv) ensure(idx);
  for (let i = rs; i < re; i++) ensure(i);
  for (const idx of blw) ensure(idx);
  while (pc < pool.length) s.h.$removeInstance(pool[pc++].instance);

  if (s.st && s.st.index !== sIdx) { s.h.$removeInstance(s.st.instance); s.st = null; }
  if (sIdx >= 0 && !s.st) s.st = mount(sIdx, itemAt(s, sIdx));

  // Prune departed sparse deviations BEFORE writing spacers so scroll anchor and
  // spacer heights stay atomically consistent within the same frame.
  if (s.me && s.sp) {
    const keepSet = new Set<number>(next.keys());
    if (s.st) keepSet.add(s.st.index);
    const pruneDelta = s.me.pruneSparse(keepSet, s.ai);
    if (pruneDelta !== 0) {
      if (!s.pin) shiftScroll(s, pruneDelta);
      totPx = totalPx(s);
    }
  }

  let cur: Node | null = s.b.start;
  moveNodeBefore(s.el, s.ss, cur ? cur.nextSibling : s.el.firstChild);
  cur = s.ss;

  let gu = 0;
  const placeGap = (px: number): void => {
    if (px <= 0) return;
    const sp = s.gs[gu] ?? (s.gs[gu] = createSpacerElement(s.d, s.p, 'gap'));
    gu++;
    setSpacerHeight(sp, s.p, px);
    moveNodeBefore(s.el, sp, cur ? cur.nextSibling : null);
    cur = sp;
  };

  for (const g of s.gs) g.remove();

  if (s.st && s.st.index < rs) abv.push(s.st.index);
  if (abv.length > 1) abv.sort(asc);

  let firstIdx = rs;
  let pe = -1;
  for (const idx of abv) {
    const r = idx === s.st?.index ? s.st : next.get(idx);
    if (!r) continue;
    if (pe < 0) firstIdx = idx;
    else placeGap(offOf(s, idx) - offOf(s, pe));
    cur = moveInstanceAfter(cur, s.el, r.instance);
    pe = idx + 1;
  }
  if (pe >= 0) placeGap(offOf(s, rs) - offOf(s, pe));

  for (let i = rs; i < re; i++) {
    const r = next.get(i);
    if (r) cur = moveInstanceAfter(cur, s.el, r.instance);
  }

  let lastEnd = re;
  for (const idx of blw) {
    const r = next.get(idx);
    if (!r) continue;
    placeGap(offOf(s, idx) - offOf(s, lastEnd));
    cur = moveInstanceAfter(cur, s.el, r.instance);
    lastEnd = idx + 1;
  }

  s.gs.length = gu;
  moveNodeBefore(s.el, s.es, cur ? cur.nextSibling : null);

  applySpacers(s, offOf(s, firstIdx), offOf(s, lastEnd), totPx, rf);
  s.rows = next;
  s.ws = rs;
  s.we = re;
  syncInstances(s);

  if (s.me) {
    s.me.syncObserved(s.d, Array.from(s.rows.values()), (deltaAbove) => {
      if (s.dis || s.sus) return;
      if (!s.pin && !s.sc) shiftScroll(s, deltaAbove);
      reconcileViewport(s, true);
      if (s.pin) scrollToBottom(s);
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
  s.me?.reset(tot, s.sp, s.rs);

  const anchor = s.b.start;
  const endMarker = marker?.end ?? null;
  if (endMarker) stale.push(endMarker);

  if (s.gr && gridStrategy && anchor) {
    [s.ss, s.es, s.rows, s.gw, s.lgw] = gridStrategy.adoptSSR(s.h, s.b, s.p, s.rs, s.cs, seed, s.el, anchor, endMarker, blockMeta, items, stale, s.am, s.ac);
  } else {
    let fEnd: Element | null = null;
    let sStart: Comment | null = null;
    let sEnd: Comment | null = null;

    for (let c = anchor?.nextSibling ?? null; c && c !== endMarker; c = c.nextSibling) {
      if (c.nodeType === 1) {
        const sp = (c as Element).getAttribute('data-wv-spacer');
        if (sp === 'start' || sp === 'grid-start') s.ss = c as Element;
        else if (sp === 'end' || sp === 'grid-end') s.es = fEnd = c as Element;
        else if (sp === 'gap') s.gs.push(c as Element);
      } else if (c.nodeType === 8) {
        const d = (c as Comment).data;
        if (d === 'wvs') sStart = c as Comment;
        else if (d === '/wvs') sEnd = c as Comment;
      }
    }

    const hydrateRow = (g: number, val: unknown, known: boolean, start: Comment, end: Node | null): RenderedRow => {
      const inst = s.h.$hydrate(s.el, blockMeta, { name: s.b.itemVar, value: val, parent: s.b.scope, known }, start, end);
      inst.parent = s.b.owner;
      return { index: g, key: extractItemKey(val, s.kp, g), instance: inst, element: firstRowElement(inst) };
    };

    if (sStart && sEnd && seed?.stickyIndex !== undefined) {
      const si = seed.stickyIndex;
      const ls = s.sp ? si - ds : si;
      const sv = ls >= 0 && ls < items.length ? items[ls] : undefined;
      s.st = hydrateRow(si, sv, sv !== undefined, sStart, sEnd);
      stale.push(sStart, sEnd);
    }

    const im = marker?.items ?? (EMPTY as unknown as Comment[]);
    const ssrStart = seed?.start ?? ds;
    for (let j = 0; j < im.length; j++) {
      const g = ssrStart + j;
      const l = s.sp ? g - ds : g;
      const has = l >= 0 && l < items.length;
      const val = has ? items[l] : undefined;
      if (!has) s.h.$hasUnknownScopes = true;
      const row = hydrateRow(g, val, has, im[j], j + 1 < im.length ? im[j + 1] : (fEnd ?? endMarker));
      rowAria(s, row, g);
      s.rows.set(g, row);
      stale.push(im[j]);
    }
    s.ws = ssrStart;
    s.we = ssrStart + im.length;
  }

  syncInstances(s);
  attach(s);
  detectPreActivation(s);

  if (s.pin && relTop(s) > 2) s.pin = false;
  reconcileViewport(s, true);
  if (s.pin) scrollToBottom(s);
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

  if (s.me && (tot !== prevTot || (!s.sp && items !== prevItems))) {
    s.me.reset(tot, s.sp, s.rs, s.sp ? undefined : prevItems, s.sp ? undefined : items, s.kp);
  }

  let shiftPx = 0;
  if (!s.sp && !s.gr && prevAk !== undefined && prevAi >= 0 && items !== prevItems) {
    const ni = findKey(s, prevAk, items);
    if (ni >= 0) {
      shiftPx = s.me ? s.me.offsetOf(ni) - prevAo : (ni - prevAi) * s.rs;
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
        updateRow(s, ex, g, items[i], key);
        remapped.set(g, ex);
      }
    }
    for (const [k, r] of byKey) {
      if (s.sp && s.le.has(k)) remapped.set(r.index, r);
      else s.h.$removeInstance(r.instance);
    }
    s.rows = remapped;
  }

  if (!s.pin) shiftScroll(s, shiftPx);
  reconcileViewport(s, true, true);
  if (s.pin) scrollToBottom(s);

  if (del) recoverFocus(s, del.key, del.idx);
  if (s.sw && hasItem(s, s.sw.i)) {
    const w = s.sw;
    s.sw = null;
    reconcileViewport(s, true, false);
    w.r(true);
  }
}

function alignTop(off: number, sz: number, vh: number, align: string, cur: number, maxS: number): number {
  const end = off + sz - vh;
  const n = align === 'start' ? off
    : align === 'end' ? end
    : align === 'center' ? off - (vh - sz) / 2
    : off < cur ? off : off + sz > cur + vh ? end : cur;
  return max(0, min(maxS, n));
}

async function scrollToIdx(s: VState, index: number, opts: VirtualScrollToOptions = {}): Promise<boolean> {
  if (s.dis || s.tot <= 0) return false;
  const jid = ++s.sj;
  const dead = (): boolean => s.dis || s.sj !== jid;
  cancelJump(s);
  s.vis = true;
  s.pend = false;
  refreshOrigin(s);
  const ci = max(0, min(s.tot - 1, Math.floor(index)));
  const align = opts.align ?? 'nearest';
  const behavior = opts.behavior ?? 'auto';

  const vh = s.vh;
  const tOff = s.gr ? Math.floor(ci / totalCols(s)) * s.rs : offOf(s, ci);
  const rSz = s.gr ? s.rs : sizeOf(s, ci);
  const tot = totalPx(s);
  const nxt = alignTop(tOff, rSz, vh, align, logicalTop(s), max(0, tot - vh));

  const railRes = s.rl && tot > SAFE_NATIVE_EXTENT_PX
    ? s.rl.scrollToLogical(nxt, vh, tot, tOff, tOff + rSz)
    : null;
  const physTop = railRes ? railRes.physicalScrollTop : nxt;
  const effBeh: ScrollBehavior = railRes?.rebased ? 'instant' : behavior;

  let physLeft: number | undefined;
  if (s.gr && s.p.cs) {
    const colOff = (ci % totalCols(s)) * s.cs;
    const cl = abs(relLeft(s));
    if (colOff < cl || colOff + s.cs > cl + s.vw) {
      physLeft = max(0, colOff - Math.floor((s.vw - s.cs) / 2));
    }
  }

  const r = s.sr;
  if (writeTop(s, physTop, effBeh, physLeft) && r) {
    if (!await waitSmoothScroll(s, r, max(0, s.oy + physTop), physLeft !== undefined ? max(0, s.ox + physLeft) : undefined) || dead()) {
      return false;
    }
  }

  if (s.p.an === ANCHOR_END) s.pin = ci === s.tot - 1;
  reconcileViewport(s, true);

  if (s.sp && !hasItem(s, ci)) {
    const hi = min(s.tot, ci + 40);
    dispatchRange(s, ci, hi, ci, hi);
    const ok = await new Promise<boolean>((resolve) => { s.sw = { i: ci, r: resolve }; });
    if (!ok || dead()) return false;
  }

  await s.h.$whenRendered();
  if (dead()) return false;

  if (s.me) {
    const ref = offOf(s, ci);
    if (abs(ref - tOff) > 1 || !s.rows.has(ci)) {
      writeTop(s, alignTop(ref, sizeOf(s, ci), vh, align, logicalTop(s), max(0, totalPx(s) - vh)));
      reconcileViewport(s, true);
      await s.h.$whenRendered();
      if (dead()) return false;
    }
  }

  const row = s.rows.get(ci);
  if (opts.focus && row) focusRowElement(row.element, s.el);
  return Boolean(row);
}

function scrollToKey(s: VState, key: RepeatKey, opts?: VirtualScrollToOptions): Promise<boolean> {
  if (!s.dis) {
    for (const r of s.rows.values()) if (r.key === key) return scrollToIdx(s, r.index, opts);
    const loc = findKey(s, key, s.items);
    if (loc >= 0) return scrollToIdx(s, s.sp ? s.ds + loc : loc, opts);
  }
  return Promise.resolve(false);
}

function disposeState(s: VState): void {
  if (s.dis) return;
  s.dis = true;
  detach(s);
  s.me?.dispose();
  s.me = null;
  if (s.gr && gridStrategy) gridStrategy.dispose(s.el, s.gw);
  s.rows.clear();
  s.le.clear();
  if (s.st) { s.h.$removeInstance(s.st.instance); s.st = null; }
  s.pr?.remove(); s.pr = null;
  while (s.gs.length) s.gs.pop()!.remove();
  s.ss.remove();
  s.es.remove();
  hostStates.get(s.h)?.delete(s);
  bindingStates.delete(s.b);
}

function installVirtualRuntime(): void {
  const proto = TemplateElement.prototype as unknown as VirtualHostElement;
  if (proto.$virtualInstalled) return;
  proto.$virtualInstalled = 1;

  const {
    $hydrate: origHydrate,
    $hydrateRepeats: origHydrateRepeats,
    $wireStructuralSlots: origWireStructural,
    $updateInstance: origUpdateInstance,
    $buildPathIndex: origBuildPathIndex,
    $disposeInstance: origDisposeInstance,
    connectedCallback: origConnected,
    disconnectedCallback: origDisconnected,
  } = proto;

  const metaStack: TemplateBlockMeta[] = [];

  const resolveAnc = (plan: VirtualPlanV1, el: HTMLElement, elements: readonly (Node | undefined)[]): HTMLElement | null =>
    Array.isArray(plan.sr)
      ? ((elements[plan.sr[0]] as HTMLElement | undefined) ?? null)
      : (typeof plan.sr === 'string' ? findEnclosingById(el, plan.sr) : null);

  proto.$hydrate = function (this: VirtualHostElement, ssrRoot, meta, scope, rs, re) {
    metaStack.push(meta);
    try { return origHydrate.call(this, ssrRoot, meta, scope, rs, re); }
    finally { metaStack.pop(); }
  };

  proto.$hydrateRepeats = function (this: VirtualHostElement, instance, repeats, context) {
    const plans = metaStack[metaStack.length - 1]?.vp;
    if (!plans?.length) { origHydrateRepeats.call(this, instance, repeats, context); return; }

    const ctx = context as {
      root: Node;
      index: { elements: readonly (Node | undefined)[]; repeats: { start: Comment; items: Comment[]; end: Comment | null }[] };
      stale: Node[];
    };
    const markers = ctx.index.repeats.length === repeats.length ? ctx.index.repeats : null;

    for (let i = 0; i < repeats.length; i++) {
      const plan = plans.find((p) => p.r === i);
      if (!plan) {
        const tmp: TemplateInstance = { ...instance, repeats: new Array<RepeatBinding>(1) };
        origHydrateRepeats.call(this, tmp, [repeats[i]], { ...ctx, index: { ...ctx.index, repeats: markers ? [markers[i]] : [] } });
        instance.repeats[i] = tmp.repeats[0];
        continue;
      }
      const [collection, itemVar, blockIndex, , keyPath] = repeats[i];
      const marker = markers?.[i] ?? null;
      const bm = this.$block(blockIndex, instance.fragment);
      const anchor = marker?.start ?? this.ownerDocument.createComment('');
      const el = (anchor.parentNode ?? ctx.root) as HTMLElement;
      const binding: RepeatBinding = {
        collection, itemVar, blockIndex, container: el, start: anchor,
        scope: instance.scope, owner: instance, instances: [], synced: true,
        fixed: (plan.fl & FLAG_PURE_FLAT_ROW) !== 0,
      };
      if (keyPath !== undefined) binding.keyState = createRepeatKeyState(keyPath);
      instance.repeats[i] = binding;

      if (bm && el.nodeType === 1) {
        adoptSSR(createState(this, binding, plan, el, resolveAnc(plan, el, ctx.index.elements)), bm, marker, consumeSeedById(readSeedId(anchor, marker?.end ?? null)), ctx.stale);
      }
    }
  };

  proto.$wireStructuralSlots = function (this: VirtualHostElement, instance, meta, elements, pending, count) {
    const res = origWireStructural.call(this, instance, meta, elements, pending, count);
    const plans = meta.vp;
    if (!plans?.length) return res;
    for (const plan of plans) {
      const binding = instance.repeats[plan.r];
      if (!binding?.container || binding.container.nodeType !== 1) continue;
      const el = binding.container as HTMLElement;
      const st = createState(this, binding, plan, el, resolveAnc(plan, el, elements));
      queueMicrotask(() => { if (!st.dis && this.isConnected) syncData(st); });
    }
    return res;
  };

  proto.$updateInstance = function (this: VirtualHostElement, bindings, requireKnown) {
    const reps = bindings.repeats;
    let virt: VState[] | undefined;
    let ord: RepeatBinding[] | undefined;
    for (let i = 0; i < reps.length; i++) {
      const st = bindingStates.get(reps[i]);
      if (st) {
        if (!virt) { virt = []; ord = reps.slice(0, i); }
        virt.push(st);
      } else if (ord) ord.push(reps[i]);
    }
    if (!virt) { origUpdateInstance.call(this, bindings, requireKnown); return; }
    origUpdateInstance.call(this, { ...bindings, repeats: ord! }, requireKnown);
    for (const s of virt) syncData(s);
  };

  proto.$buildPathIndex = function (this: VirtualHostElement) {
    origBuildPathIndex.call(this);
    const states = hostStates.get(this);
    if (!states?.size || !this.$pathIndex || typeof this.$pathIndex === 'string') return;
    const idx = this.$pathIndex;
    const obs = this.$observableNames();
    const empty = () => ({ texts: [] as unknown[], attrs: [] as unknown[], conds: [] as unknown[], repeats: [] as RepeatBinding[] });
    const bind = (path: string | undefined, rep: RepeatBinding): void => {
      if (!path) return;
      const dot = path.indexOf('.');
      const root = dot < 0 ? path : path.slice(0, dot);
      let b = obs.has(root) || this.$usesTemplateState(root)
        ? (idx.get(root) ?? (idx.set(root, empty()), idx.get(root)!))
        : (this.$wildcardBindings ??= empty());
      if (!b.repeats.includes(rep)) b.repeats = [...b.repeats, rep];
    };
    for (const s of states) {
      bind(s.p.ct, s.b);
      bind(s.p.st, s.b);
      if (typeof s.p.cp === 'string') bind(s.p.cp, s.b);
    }
  };

  proto.$disposeInstance = function (this: VirtualHostElement, root, removeNodes, retain) {
    const stack: TemplateInstance[] = [root];
    while (stack.length) {
      const inst = stack.pop()!;
      for (const rep of inst.repeats) {
        const st = bindingStates.get(rep);
        if (st) disposeState(st);
        else for (const child of rep.instances) stack.push(child);
      }
      for (const c of inst.conds) if (c.instance) stack.push(c.instance);
    }
    origDisposeInstance.call(this, root, removeNodes, retain);
  };

  proto.connectedCallback = function (this: VirtualHostElement) {
    origConnected.call(this);
    hostStates.get(this)?.forEach((s) => {
      if (s.sus && !s.dis) {
        s.sus = false;
        attach(s);
        if (s.sv > 0) { writeTop(s, s.sv); if (relTop(s) > 0) s.sv = 0; }
        reconcileViewport(s, true);
      }
    });
  };

  proto.disconnectedCallback = function (this: VirtualHostElement) {
    hostStates.get(this)?.forEach((s) => {
      if (!s.sus && !s.dis) { s.sus = true; s.sv = logicalTop(s, relTop(s) || s.lst); detach(s); }
    });
    origDisconnected.call(this);
  };

  const resolveTarget = (host: VirtualHostElement, target?: number | Element): VState | undefined => {
    const states = hostStates.get(host);
    if (!states) return undefined;
    let i = 0;
    for (const s of states) {
      if (target === undefined || (typeof target === 'number' ? i === target : s.el === target || s.anc === target)) return s;
      i++;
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
