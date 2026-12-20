// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in 1D fixed-pitch virtualizer kernel (`@microsoft/webui-framework/virtual/fixed.js`).
 *
 * Uses module-local free functions and a compact state record so minifiers
 * mangle every internal symbol and minimize parsed/compiled JS memory in V8.
 */

import { createRepeatKeyState } from '../element/diff.js';
import { installRenderCompletionRuntime } from '../render-completion.js';
import type {
  RepeatBinding,
  RepeatKey,
  ScopeFrame,
  TemplateInstance,
} from '../element/types.js';
import { evalCondition, TemplateElement } from '../template-element.js';
import type {
  PathSpec,
  TemplateBlockMeta,
  VirtualFocusRecoveredDetail,
  VirtualPlanV1,
  VirtualRangeDetail,
  VirtualScrollToOptions,
  VirtualSeedV1,
} from '../template-types.js';
export type { VirtualFocusRecoveredDetail, VirtualRangeDetail };
import {
  announcePolite,
  consumeRepeatSeed,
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
  parentAcrossShadow,
  resolveInstanceAriaPosMask,
  resolveNonNegativeInt,
  setAttrIfDiff,
  setRowAriaPosition,
  setSpacerHeight,
  snapshotSeeds,
} from './dom.js';
import {
  ANCHOR_END,
  CONTAINER_LIST,
  CONTAINER_TABLE_BODY,
  DEFAULT_REST_OVERSCAN,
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
export function registerMeasuredEngine(factory?: MeasuredEngineFactory): void {
  measuredFactory = factory;
}
export function registerGridStrategy(strategy?: GridStrategy): void {
  gridStrategy = strategy;
}
export function registerRailEngine(factory?: RailEngineFactory): void {
  railFactory = factory;
}

const EMPTY: readonly unknown[] = [];
const { abs, ceil, floor, max, min } = Math;
let warned: Set<string> | undefined;
const hostStates = new WeakMap<VirtualHostElement, Set<VState>>();
const bindingStates = new WeakMap<RepeatBinding, VState | null>();

function warnOnce(id: string, msg: string): void {
  if (typeof __WEBUI_DEV__ !== 'undefined' && !__WEBUI_DEV__) return;
  if ((warned ??= new Set()).has(id)) return;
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
  an: HTMLElement | null;
  sr?: HTMLElement | Window | null;
  sp: boolean;
  gr: boolean;
  am: number;
  ac: number;
  tb?: HTMLTableElement | null;
  th: number;
  kp?: PathSpec;
  rs: number;
  cs: number;
  vh: number;
  vw: number;
  rh: number;
  cw: number;
  rt: boolean;
  vi: boolean;
  pd?: boolean;
  pr?: HTMLElement | null;
  ss: Element;
  es: Element;
  gs: Element[];
  rm: Map<number, RenderedRow>;
  gw: Map<number, HTMLElement>;
  le: Map<RepeatKey, LeaseInfo>;
  st?: RenderedRow | null;
  me?: MeasuredEngine | null;
  rl: RailState | null;
  ws: number;
  we: number;
  lw?: GridViewportResult | null;
  tt: number;
  ds: number;
  it: readonly unknown[];
  ak?: RepeatKey;
  ai: number;
  ao: number;
  pi: boolean;
  pg?: boolean;
  oy: number;
  ox: number;
  lt: number;
  ts: number;
  vl: number;
  lk: string;
  rf: number;
  su?: boolean;
  di?: boolean;
  so?: ResizeObserver | null;
  io?: IntersectionObserver | null;
  mo?: MutationObserver | null;
  sw?: ScrollWaiter | null;
  sc?: ((ok: boolean) => void) | null;
  sa?: boolean;
  sj: number;
  sv: number;
  pv: number;
  sb: number;
  si: number;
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
  if (isWin(r)) return s.rt ? e.clientX <= 0 : e.clientX >= s.vw;
  const rect = r.getBoundingClientRect();
  return s.rt
    ? e.clientX <= rect.left + r.clientLeft
    : e.clientX >= rect.left + r.clientLeft + r.clientWidth;
}

function handleVirtualEvent(this: VState, e: Event): void {
  const t = e.type;
  const rl = this.rl;
  if (t === 'scroll') scheduleScroll(this);
  else if (t === 'scrollend') this.sc?.(true);
  else if (t === 'resize') { refreshViewport(this); refreshOrigin(this); scheduleScroll(this); }
  else if (t === 'wheel' || t === 'keydown' || t === 'touchstart') {
    if (rl && t !== 'touchstart') { rl.lastInputKind = 0; rl.setThumbDragging(false); }
    if (this.sa) cancelJump(this);
  } else if (t === 'pointerdown') {
    if ((rl || this.sa) && isOnVerticalScrollbar(this, e as PointerEvent)) {
      rl?.setThumbDragging(true);
      if (this.sa) cancelJump(this);
    }
  } else if (t === 'pointerup' || t === 'pointercancel') {
    rl?.setThumbDragging(false);
  } else if (t === 'focusout' || t === 'toggle') {
    refreshLeases(this);
  } else {
    let r: RenderedRow | undefined;
    const tNode = e.target as Node | null;
    if (tNode) for (const row of this.rm.values()) if (row.element && containsAcrossShadow(row.element, tNode)) { r = row; break; }
    if (r?.element) {
      if (t === 'compositionend') {
        const c = this.le.get(r.key);
        if (c) { c.c = false; refreshLeases(this); }
      } else {
        const f = t === 'focusin';
        acquireLease(this, r.key, r.index, f, !f, f && hasOpenPopoverOrDialog(r.element));
      }
    }
  }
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

function rowAria(s: VState, r: RenderedRow, g: number): void {
  setRowAriaPosition(r.element, g, s.tt, s.p.ck === CONTAINER_LIST, resolveInstanceAriaPosMask(s.h, r.instance, s.am, s.b.owner.fragment), s.th);
}

function makeRow(s: VState, g: number, val: unknown, inst: TemplateInstance): RenderedRow {
  const r: RenderedRow = { index: g, key: extractItemKey(val, s.kp, g), instance: inst, element: firstRowElement(inst) };
  rowAria(s, r, g);
  return r;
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
  an: HTMLElement | null,
): VState {
  const doc = host.ownerDocument;
  const gr = plan.m === MODE_GRID && !!gridStrategy;
  const sp = plan.ct !== undefined;
  const ac = +el.hasAttribute('aria-rowcount') | (+el.hasAttribute('aria-colcount') << 1);
  const s: VState = {
    h: host, d: doc, b: binding, p: plan, el, an, sp, gr,
    am: detectAuthoredAriaPosMask(host.$block(binding.blockIndex, binding.owner.fragment), true),
    ac, th: -1, kp: binding.keyState?.path,
    rs: 1, cs: 1, vh: 600, vw: 800, rh: 0, cw: 0, rt: false, vi: true,
    ss: createSpacerElement(doc, plan, gr ? 'grid-start' : 'start'),
    es: createSpacerElement(doc, plan, gr ? 'grid-end' : 'end'),
    gs: [], rm: new Map(), gw: new Map(), le: new Map(),
    rl: railFactory?.create() ?? null,
    ws: 0, we: 0, tt: 0, ds: 0, it: EMPTY,
    ai: -1, ao: 0, pi: plan.an === ANCHOR_END,
    oy: 0, ox: 0, lt: 0, ts: 0, vl: 0, lk: '', rf: 0, sj: 0, sv: 0, pv: 0, sb: 0, si: -1,
    handleEvent: handleVirtualEvent,
  };
  initPitch(s);
  if (plan.m === MODE_MEASURED) {
    if (measuredFactory) s.me = measuredFactory.create(s.rs, sp);
    else if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnOnce('m', `[WebUI] <${host.localName}> uses virtual-estimate-size without '@microsoft/webui-framework/virtual/measured.js'.`);
    }
  }
  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && plan.m === MODE_GRID && !gridStrategy) {
    warnOnce('g', `[WebUI] <${host.localName}> uses virtual-column-size without '@microsoft/webui-framework/virtual/grid.js'.`);
  }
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
  const de = s.d.documentElement;
  const win = s.d.defaultView;
  const r = s.sr;
  s.rt = win?.getComputedStyle?.(s.el).direction === 'rtl';
  const winH = win?.innerHeight || de.clientHeight || 600;
  const winW = win?.innerWidth || de.clientWidth || 800;
  if (!r || isWin(r)) { s.rh = 0; s.vh = winH; s.vw = winW; return; }
  const ch = r.clientHeight;
  const cw = r.clientWidth;
  s.rh = ch;
  s.vh = !ch || (ch > winH && r.scrollHeight <= ch + 2) ? winH : ch;
  s.vw = !cw || (cw > winW && r.scrollWidth <= cw + 2) ? winW : cw;
}

function refreshOrigin(s: VState, entry?: IntersectionObserverEntry): void {
  const r = s.sr;
  if (!r || r === s.el) { s.oy = s.ox = 0; return; }
  let top = 0;
  let left = 0;
  let right = s.vw;
  if (!isWin(r)) {
    const rr = entry ? entry.rootBounds : r.getBoundingClientRect();
    if (!rr) return;
    // IO expands the scrollport symmetrically regardless of percentage basis; a direct rect includes borders.
    top = rr.top + (entry ? max(0, rr.height - (s.rh || s.vh)) / 2 : r.clientTop);
    left = rr.left + (entry ? 0 : r.clientLeft);
    right = entry ? rr.right : left + r.clientWidth;
  }
  const cr = entry ? entry.boundingClientRect : s.el.getBoundingClientRect();
  const sx = scrollPos(r, true);
  s.oy = max(0, cr.top - top + scrollPos(r));
  s.ox = s.rt
    ? max(0, right - cr.right - sx)
    : max(0, cr.left - left + sx);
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
  return s.rt ? min(0, raw + s.ox) : max(0, raw - s.ox);
}

function shiftScroll(s: VState, delta: number): void {
  const c = relTop(s);
  if (delta !== 0 && (c > 0 || s.p.an === ANCHOR_END)) writeTop(s, max(0, c + delta));
}

function writeTop(s: VState, val: number, behavior: ScrollBehavior = 'instant', left?: number): boolean {
  const r = s.sr;
  if (!r) return false;
  const top = max(0, s.oy + val);
  const lx = left !== undefined ? (s.rt ? -1 : 1) * max(0, s.ox + left) : undefined;
  const canTo = typeof r.scrollTo === 'function';
  const smooth = (behavior === 'smooth' && canTo)
    || (behavior === 'auto' && s.d.defaultView?.getComputedStyle?.(isWin(r) ? s.d.documentElement : r)?.scrollBehavior === 'smooth');
  if (!smooth) {
    s.pg = true;
    s.lt = val;
    queueMicrotask(() => { s.pg = false; });
  }
  if (canTo) {
    r.scrollTo(lx !== undefined ? { top, left: lx, behavior } : { top, behavior });
  } else if (!isWin(r)) {
    r.scrollTop = top;
    if (lx !== undefined) r.scrollLeft = lx;
  }
  return smooth;
}

const rAF: (fn: FrameRequestCallback) => number = typeof requestAnimationFrame === 'function'
  ? requestAnimationFrame
  : (fn) => setTimeout(() => fn(Date.now()), 0) as unknown as number;

const cAF: (id: number) => void = typeof cancelAnimationFrame === 'function' ? cancelAnimationFrame : clearTimeout;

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
    queueMicrotask(() => { if (s.sc === finish) s.sa = true; });
    raf = rAF(tick);
  });
}

function resolveVal(s: VState, path: PathSpec): unknown {
  return s.h.$resolveValue(path, s.b.scope);
}

function rmInst(s: VState, inst: TemplateInstance): void {
  s.h.$removeInstance(inst);
}

function totalCols(s: VState): number {
  const cp = s.p.cp;
  return typeof cp === 'number' && cp > 0 ? cp : typeof cp === 'string' ? max(1, resolveNonNegativeInt(resolveVal(s, cp), 1)) : 1;
}

function offOf(s: VState, i: number): number {
  return s.me ? s.me.offsetOf(i) : i * s.rs;
}

function sizeOf(s: VState, i: number): number {
  return s.me ? s.me.sizeOf(i) : s.rs;
}

function totalPx(s: VState): number {
  if (s.gr) return ceil(s.tt / totalCols(s)) * s.rs;
  return s.me ? s.me.totalSize() : s.tt * s.rs;
}

function idxAt(s: VState, y: number): number {
  if (s.tt <= 0) return 0;
  if (s.me) return s.me.indexAtOffset(y);
  const i = floor(max(0, y) / s.rs);
  return i >= s.tt ? s.tt - 1 : i;
}

function activeRail(s: VState, tot = totalPx(s)): RailState | null {
  return tot > SAFE_NATIVE_EXTENT_PX ? s.rl : null;
}

function logicalTop(s: VState, phys = relTop(s)): number {
  const rl = activeRail(s);
  return rl ? rl.logicalOriginPx + phys : phys;
}

function scrollToBottom(s: VState): void {
  const tot = totalPx(s);
  const maxL = max(0, tot - s.vh);
  const rl = activeRail(s, tot);
  writeTop(s, rl
    ? rl.scrollToLogical(maxL, s.vh, tot, maxL, tot).physicalScrollTop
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
const ROOT_EVS = ['scroll', 'scrollend', 'wheel', 'keydown', 'pointerdown', 'touchstart'] as const;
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

function observePreceding(s: VState, r: HTMLElement | Window, mo?: MutationObserver | null): void {
  const stop: Node | null = isWin(r) ? s.d.body : r;
  for (let cur: Node | null = s.el; cur && cur !== stop; cur = parentAcrossShadow(cur)) {
    if (cur.parentNode) mo?.observe(cur.parentNode, { childList: true });
    for (let prev = (cur as Element).previousElementSibling; prev; prev = prev.previousElementSibling) {
      s.so?.observe(prev);
    }
  }
}

function attach(s: VState): void {
  ensureVirtualBaseCss(s.el);
  if (!s.an && typeof s.p.sr === 'string') s.an = findEnclosingById(s.el, s.p.sr);
  resolveTableMeta(s);
  const r: HTMLElement | Window = s.p.sr === 1 ? (s.d.defaultView ?? window) : (s.an ?? s.el);
  s.sr = r;
  refreshViewport(s);
  if (s.p.ru || s.p.cu) initPitch(s);
  refreshOrigin(s);
  bindListeners(s, r, true);

  const probe = ensureProbe(s);
  const t = isWin(r) ? s.d.body : r;
  if (typeof ResizeObserver === 'function') {
    s.so = new ResizeObserver((entries) => {
      if (s.di || s.su) return;
      let resized = false;
      let inv = false;
      for (const e of entries) {
        const tg = e.target;
        const b = e.borderBoxSize?.[0];
        const iw = b ? b.inlineSize : e.contentRect.width;
        const ih = b ? b.blockSize : e.contentRect.height;
        if (tg === s.pr) {
          const nr = s.p.ru ? ih / 10 : 0;
          const nc = s.p.cu ? iw / 10 : 0;
          if (nr > 0 && abs(nr - s.rs) > 0.01) { s.rs = nr; inv = true; }
          if (nc > 0 && abs(nc - s.cs) > 0.01) { s.cs = nc; inv = true; }
        } else if (iw > 0 || ih > 0 || (tg !== s.el && tg !== t)) {
          if (s.me && tg === s.el && iw > 0) {
            if (s.cw > 0 && abs(iw - s.cw) > 1) inv = true;
            s.cw = iw;
          }
          resized = true;
        } else if (tg === s.el && s.sr === s.el) {
          s.sv = s.lt || s.pv;
        }
      }
      const { vh, vw, oy, ox } = s;
      if (resized) {
        refreshViewport(s);
        refreshOrigin(s);
        if (s.sr === s.el && s.sv > 0 && relTop(s) === 0) {
          writeTop(s, s.sv);
          if (relTop(s) > 0) { s.sv = 0; reconcileViewport(s, true); }
        }
      }
      if (inv) { s.me?.reset(s.tt, s.sp, s.rs); reconcileViewport(s, true); }
      else if (resized && (s.vh !== vh || s.vw !== vw || abs(s.oy - oy) > 0.5 || abs(s.ox - ox) > 0.5)) scheduleScroll(s);
    });
    const box = { box: 'border-box' as const };
    if (t) s.so.observe(t);
    if (s.me && s.el !== t) s.so.observe(s.el, box);
    if (probe) s.so.observe(probe, box);
  }

  // Outer scroll roots observe preceding flow siblings (ResizeObserver) + direct
  // ancestor childList changes (MutationObserver) and use IntersectionObserver
  // gating so origin stays fresh with zero scroll-time layout readbacks.
  if (r !== s.el) {
    if (typeof MutationObserver === 'function') {
      s.mo = new MutationObserver((recs) => {
        if (s.di || s.su) return;
        for (const rec of recs) for (const n of rec.removedNodes) if (n.nodeType === 1) s.so?.unobserve(n as Element);
        observePreceding(s, r);
        const { oy, ox } = s;
        refreshOrigin(s);
        if (abs(s.oy - oy) > 0.5 || abs(s.ox - ox) > 0.5) scheduleScroll(s);
      });
    }
    observePreceding(s, r, s.mo);
    if (typeof IntersectionObserver === 'function') {
      s.io = new IntersectionObserver((entries) => {
        const entry = entries[entries.length - 1];
        if (s.di || s.su || !entry) return;
        s.vi = entry.isIntersecting;
        refreshOrigin(s, entry);
        if (s.vi && s.pd) { s.pd = false; reconcileViewport(s, true); }
      }, { root: isWin(r) ? null : r, rootMargin: '100% 0px' });
      s.io.observe(s.el);
    }
  }
}

function cancelJump(s: VState): void {
  s.sc?.(false);
  if (s.sw) { const w = s.sw; s.sw = null; w.r(false); }
}

function detach(s: VState): void {
  cancelJump(s);
  cAF(s.rf); s.rf = 0;
  s.me?.unobserve();
  if (s.sr) {
    bindListeners(s, s.sr, false);
    s.rl?.setThumbDragging(false);
    s.sr = null;
  }
  s.so?.disconnect();
  s.io?.disconnect();
  s.mo?.disconnect();
  s.so = s.io = s.mo = null;
}

function scheduleScroll(s: VState): void {
  if (s.di || s.su) return;
  if (s.pg) { s.pg = false; return; }
  if (s.io && !s.vi) { s.pd = true; return; }
  if (s.rf) return;
  s.rf = rAF((now) => {
    s.rf = 0;
    if (s.di || s.su) return;
    const cur = relTop(s);
    const dt = max(1, now - s.ts);
    s.vl = dt < 200 ? ((cur - s.lt) / dt) * 8.33 : 0;
    s.pv = cur === 0 && s.lt > 0 ? s.lt : 0;
    s.lt = cur;
    s.ts = now;
    if (s.p.an === ANCHOR_END) s.pi = (max(0, min(totalPx(s), SAFE_NATIVE_EXTENT_PX) - s.vh) - cur) <= 2;
    reconcileViewport(s, false, false, cur);
  });
}

function loadData(s: VState, seed?: VirtualSeedV1): void {
  const v = resolveVal(s, s.b.collection);
  const items = Array.isArray(v) ? v : EMPTY;
  const tot = s.p.ct ? resolveNonNegativeInt(resolveVal(s, s.p.ct), seed?.total ?? items.length) : items.length;
  s.it = items;
  s.tt = tot;
  s.ds = s.p.st ? min(resolveNonNegativeInt(resolveVal(s, s.p.st), seed?.start ?? 0), tot) : 0;
}

function hasItem(s: VState, g: number): boolean {
  if (g < 0 || g >= s.tt) return false;
  const l = s.sp ? g - s.ds : g;
  return l >= 0 && l < s.it.length;
}

function itemAt(s: VState, g: number): unknown {
  return s.it[s.sp ? g - s.ds : g];
}

function findKey(s: VState, key: RepeatKey): number {
  for (let i = 0; i < s.it.length; i++) {
    const g = s.sp ? s.ds + i : i;
    if (extractItemKey(s.it[i], s.kp, g) === key) return g;
  }
  return -1;
}

function syncInstances(s: VState): void {
  const arr = new Array<TemplateInstance>(s.rm.size);
  let i = 0;
  for (const r of s.rm.values()) arr[i++] = r.instance;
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

function refreshLeases(s: VState): void {
  if (s.le.size === 0) return;
  const act = deepActiveElement(s.d);
  for (const [k, info] of s.le) {
    const row = s.rm.get(info.i);
    const el = row?.key === k ? row.element : null;
    if (!el?.isConnected) { s.le.delete(k); continue; }
    info.f = containsAcrossShadow(el, act);
    info.p = hasOpenPopoverOrDialog(el);
    if (!info.f && !info.c && !info.p) s.le.delete(k);
  }
}

function recoverFocus(s: VState, deletedKey: RepeatKey, deletedIdx: number): void {
  const ti = s.tt === 0 ? -1 : min(deletedIdx, s.tt - 1);
  if (ti >= 0 && !s.rm.has(ti) && hasItem(s, ti)) {
    void scrollToIdx(s, ti, { align: 'nearest', behavior: 'instant', focus: false });
  }
  const row = ti >= 0 ? s.rm.get(ti) : undefined;
  focusRowElement(row?.element ?? null, s.el);
  const detail: VirtualFocusRecoveredDetail & { targetKey?: RepeatKey } = { deletedKey, targetIndex: ti };
  if (row) detail.targetKey = row.key;
  const ev = new CustomEvent<VirtualFocusRecoveredDetail>('virtualfocusrecovered', {
    detail, bubbles: true, composed: true, cancelable: true,
  });
  if (s.h.dispatchEvent(ev)) {
    announcePolite(
      s.d,
      `Item removed. ${ti >= 0 ? `Focus moved to item ${ti + 1} of ${s.tt}.` : 'List is empty.'}`,
    );
  }
}

function mkScope(s: VState, value: unknown, known = true): ScopeFrame {
  return { name: s.b.itemVar, value, parent: s.b.scope, known };
}

function findSticky(s: VState, before: number): number {
  const lim = min(before, s.it.length);
  if (lim <= s.sb && s.si < lim) return (s.sb = lim, s.si);
  const paths = (s.b.owner.fragment ?? s.h.$meta)?.p;
  const probe = mkScope(s, undefined);
  const stop = lim > s.sb ? s.sb : 0;
  let hit = stop ? s.si : -1;
  for (let i = lim - 1; i >= stop; i--) {
    probe.value = s.it[i];
    if (evalCondition(s.h as unknown as TemplateElement, s.p.sk!, probe, paths)) { hit = i; break; }
  }
  return (s.sb = lim, s.si = hit);
}

function dispatchRange(s: VState, start: number, end: number, os: number, oe: number): void {
  const ev = new CustomEvent<VirtualRangeDetail>('virtual-range', {
    detail: { start, end, overscanStart: os, overscanEnd: oe, total: s.tt },
  });
  if (s.p.rh) {
    const [fnName, specs] = s.p.rh;
    const fn = (s.h as unknown as Record<string, unknown>)[fnName];
    if (typeof fn === 'function') {
      fn.apply(s.h, specs.map((a) => (
        a[0] === 'e' ? ev : a[0] === 'p' ? resolveVal(s, a[1]) : a[0] === 'b' ? a[1] === 1 : a[0] === 'z' ? null : a[1]
      )));
    }
  }
  s.h.dispatchEvent(ev);
}

function maybeDispatchRange(s: VState, vs: number, ve: number, os: number, oe: number): void {
  const k = `${os}:${oe}:${s.tt}`;
  if (k === s.lk) return;
  s.lk = k;
  dispatchRange(s, vs, ve, os, oe);
}

function applySpacers(s: VState, startPx: number, endPx: number, totPx: number, rf: RailFrameResult | null): void {
  const rl = activeRail(s, totPx);
  const lim = min(totPx, SAFE_NATIVE_EXTENT_PX);
  const top = rl ? rl.toPhysicalOffset(startPx) : min(startPx, lim);
  setSpacerHeight(s.ss, s.p, top);
  setSpacerHeight(s.es, s.p, max(0, lim - max(top, rl ? rl.toPhysicalOffset(endPx) : endPx)));
  if (rl && rf?.rebased) writeTop(s, rf.physicalScrollTop);
}

function reconcileViewport(s: VState, force: boolean, dataChanged = false, phys = relTop(s)): void {
  if (s.di || s.su) return;
  if (s.le.size) refreshLeases(s);
  const tot = s.tt;
  const vh = s.vh;
  const totPx = totalPx(s);
  if (s.tb && tot > 0) setAttrIfDiff(s.tb, 'aria-rowcount', String(s.th + tot));

  if ((typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) && totPx > SAFE_NATIVE_EXTENT_PX && !s.rl) {
    warnOnce('r', `[WebUI] <${s.h.localName}> extent exceeds ${SAFE_NATIVE_EXTENT_PX}px without '@microsoft/webui-framework/virtual/rail.js'. Clamping physical spacer height.`);
  }

  const ov = s.p.ov;
  const oTrail = ov !== undefined ? min(MAX_EXPLICIT_OVERSCAN, max(0, ov)) : DEFAULT_REST_OVERSCAN;
  const oLead = ov !== undefined
    ? oTrail
    : min(MAX_VELOCITY_LEADING_OVERSCAN, ceil(DEFAULT_REST_OVERSCAN + (abs(s.vl) / max(1, s.rs)) * 3));
  const oBef = s.vl >= 0 ? oTrail : oLead;
  const oAft = s.vl >= 0 ? oLead : oTrail;

  let logTop = phys;
  const rl = activeRail(s, totPx);
  const rf = rl ? rl.beginFrame(phys, vh, totPx) : null;
  if (rf) logTop = rf.logicalScrollTop;

  if (s.gr) {
    const tc = totalCols(s);
    const gw = gridStrategy!.computeWindow(s, tc, logTop, relLeft(s), oBef, oAft);
    const prev = s.lw;
    if (!force && !dataChanged && !rf?.rebased && s.le.size === 0 && prev && gw.rowStart === prev.rowStart && gw.rowEnd === prev.rowEnd && gw.colStart === prev.colStart && gw.colEnd === prev.colEnd) return;
    s.lw = gw;
    s.ws = gw.rowStart * tc;
    s.we = min(tot, gw.rowEnd * tc);
    if (s.sp) maybeDispatchRange(s, s.ws, s.we, s.ws, s.we);
    const [bStart, bEnd] = gridStrategy!.reconcile(s, tc, gw, dataChanged);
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
  const hasSt = !!s.p.sk && !s.sp;
  const abv: number[] = [];
  const blw: number[] = [];
  const lSet = new Set<number>();

  for (const [k, info] of s.le) {
    let idx = info.i;
    if (!(hasItem(s, idx) && extractItemKey(itemAt(s, idx), s.kp, idx) === k)) {
      const g = findKey(s, k);
      idx = g >= 0 ? g : (s.sp ? idx : -1);
    }
    if (idx < 0 || idx >= tot) continue;
    info.i = idx;
    lSet.add(idx);
    if (idx < rs) abv.push(idx);
    else if (idx >= re) blw.push(idx);
  }
  const asc = (a: number, b: number): number => a - b;
  blw.sort(asc);

  let sIdx = hasSt && rs > 0 ? findSticky(s, rs) : -1;
  if (sIdx >= 0 && lSet.has(sIdx)) sIdx = -1;

  const canReuse = pureFlatReuseEnabled && (s.p.fl & FLAG_PURE_FLAT_ROW) !== 0 && !hasSt && lSet.size === 0 && !s.sp && s.we > s.ws && re > rs;
  const pool: RenderedRow[] = [];
  const next = new Map<number, RenderedRow>();

  for (const [idx, row] of s.rm) {
    if ((idx >= rs && idx < re && hasItem(s, idx)) || lSet.has(idx)) next.set(idx, row);
    else if (canReuse) pool.push(row);
    else rmInst(s, row.instance);
  }

  const mount = (g: number, val: unknown): RenderedRow | null => {
    const inst = s.h.$createBlockInstance(s.b.blockIndex, mkScope(s, val), s.b.owner, s.el);
    return inst ? makeRow(s, g, val, inst) : null;
  };

  const ensure = (g: number): void => {
    if (next.has(g) || !hasItem(s, g)) return;
    const val = itemAt(s, g);
    const row = pool.pop();
    if (row) updateRow(s, row, g, val, extractItemKey(val, s.kp, g));
    const r = row ?? mount(g, val);
    if (r) next.set(g, r);
  };

  for (const idx of abv) ensure(idx);
  for (let i = rs; i < re; i++) ensure(i);
  for (const idx of blw) ensure(idx);
  for (const r of pool) rmInst(s, r.instance);

  if (s.st && s.st.index !== sIdx) { rmInst(s, s.st.instance); s.st = null; }
  if (sIdx >= 0 && !s.st) s.st = mount(sIdx, itemAt(s, sIdx));

  // Prune departed sparse deviations BEFORE writing spacers so scroll anchor and
  // spacer heights stay atomically consistent within the same frame.
  if (s.me && s.sp) {
    const pruneDelta = s.me.pruneSparse(next, s.ai);
    if (pruneDelta !== 0) {
      if (!s.pi) shiftScroll(s, pruneDelta);
      totPx = totalPx(s);
    }
  }

  moveNodeBefore(s.el, s.ss, s.b.start ? s.b.start.nextSibling : s.el.firstChild);
  let cur: Node | null = s.ss;
  let gu = 0;

  for (const g of s.gs) g.remove();

  if (s.st) abv.push(s.st.index);
  abv.sort(asc);

  let firstIdx = rs;
  let pe = -1;
  const place = (idx: number, r: RenderedRow | undefined): void => {
    if (!r) return;
    if (pe < 0) firstIdx = idx;
    else {
      const px = offOf(s, idx) - offOf(s, pe);
      if (px > 0) {
        const sp = s.gs[gu] ?? (s.gs[gu] = createSpacerElement(s.d, s.p, 'gap'));
        gu++;
        setSpacerHeight(sp, s.p, px);
        moveNodeBefore(s.el, sp, cur!.nextSibling);
        cur = sp;
      }
    }
    cur = moveInstanceAfter(cur, s.el, r.instance);
    pe = idx + 1;
  };
  for (const idx of abv) place(idx, idx === s.st?.index ? s.st : next.get(idx));
  for (let i = rs; i < re; i++) place(i, next.get(i));
  for (const idx of blw) place(idx, next.get(idx));

  s.gs.length = gu;
  moveNodeBefore(s.el, s.es, cur!.nextSibling);

  applySpacers(s, offOf(s, firstIdx), offOf(s, pe < 0 ? firstIdx : pe), totPx, rf);
  s.rm = next;
  s.ws = rs;
  s.we = re;
  syncInstances(s);

  if (s.me) {
    s.me.syncObserved(s.d, s.rm.values(), (deltaAbove) => {
      if (s.di || s.su) return;
      if (!s.pi && !s.sc) shiftScroll(s, deltaAbove);
      reconcileViewport(s, true);
      if (s.pi) scrollToBottom(s);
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
  loadData(s, seed);
  s.me?.reset(s.tt, s.sp, s.rs);

  const anchor = s.b.start;
  const endMarker = marker?.end ?? null;
  if (endMarker) stale.push(endMarker);

  if (s.gr && anchor) {
    [s.ss, s.es, s.rm, s.gw, s.lw] = gridStrategy!.adoptSSR(s, seed, anchor, endMarker, blockMeta, stale);
  } else {
    let fEnd: Element | null = null;
    let sStart: Comment | null = null;
    let sEnd: Comment | null = null;

    for (let c = anchor?.nextSibling ?? null; c && c !== endMarker; c = c.nextSibling) {
      if (c.nodeType === 1) {
        const sp = (c as Element).getAttribute('data-wv-spacer');
        if (sp?.endsWith('start')) s.ss = c as Element;
        else if (sp?.endsWith('end')) s.es = fEnd = c as Element;
        else if (sp === 'gap') s.gs.push(c as Element);
      } else if (c.nodeType === 8) {
        const d = (c as Comment).data;
        if (d === 'wvs') sStart = c as Comment;
        else if (d === '/wvs') sEnd = c as Comment;
      }
    }

    const hydrateRow = (g: number, start: Comment, end: Node | null): RenderedRow => {
      const has = hasItem(s, g);
      if (!has) s.h.$us = true;
      const val = has ? itemAt(s, g) : undefined;
      const inst = s.h.$hydrate(s.el, blockMeta, mkScope(s, val, has), start, end);
      inst.parent = s.b.owner;
      return makeRow(s, g, val, inst);
    };

    if (sStart && sEnd && seed?.stickyIndex !== undefined) {
      s.st = hydrateRow(seed.stickyIndex, sStart, sEnd);
      stale.push(sStart, sEnd);
    }

    const im = marker?.items ?? (EMPTY as unknown as Comment[]);
    const ssrStart = seed?.start ?? s.ds;
    for (let j = 0; j < im.length; j++) {
      const g = ssrStart + j;
      s.rm.set(g, hydrateRow(g, im[j], im[j + 1] ?? fEnd ?? endMarker));
      stale.push(im[j]);
    }
    s.ws = ssrStart;
    s.we = ssrStart + im.length;
  }

  syncInstances(s);
  attach(s);
  const act = deepActiveElement(s.d);
  for (const r of s.rm.values()) {
    const el = r.element;
    if (!el) continue;
    const f = containsAcrossShadow(el, act);
    const p = hasOpenPopoverOrDialog(el);
    if (f || p) acquireLease(s, r.key, r.index, f, false, p);
  }

  if (s.pi && relTop(s) > 2) s.pi = false;
  reconcileViewport(s, true);
  if (s.pi) scrollToBottom(s);
}

function layoutHeight(el: Element, keep = -1): number {
  const oh = (el as HTMLElement).offsetHeight;
  if (keep >= 0 && abs(oh - keep) <= 0.5) return keep;
  const gh = el.getBoundingClientRect().height;
  return abs(gh - oh) <= 0.5 ? gh : oh ?? gh;
}

function syncData(s: VState): void {
  if (s.di) return;
  if (!s.sr && s.h.isConnected) attach(s);

  const prevItems = s.it;
  const prevTot = s.tt;
  // A following sibling can be the browser's anchor even when the list opts
  // out. Capture the reading position before removing rows or resizing spacers.
  const outer = s.an === s.sr && s.an !== s.el && !s.gr && !s.sp && !s.pi ? s.an : null;
  const vis = !!outer?.clientHeight;
  if (vis) refreshOrigin(s);
  const beforeH = vis && s.me ? layoutHeight(s.el) : 0;
  const extent = outer ? totalPx(s) : 0;
  const top = outer && !activeRail(s, extent) ? outer.scrollTop - s.oy : -1;
  let prevAi = s.ai;
  let prevAk = s.ak;
  let prevAo = prevAi >= 0 ? offOf(s, prevAi) : s.ao;
  if (outer && top >= 0 && top < extent && prevTot > 0) {
    const liveIdx = idxAt(s, top);
    if (hasItem(s, liveIdx)) {
      prevAi = liveIdx;
      prevAk = extractItemKey(itemAt(s, liveIdx), s.kp, liveIdx);
      prevAo = offOf(s, liveIdx);
    }
  }

  loadData(s);
  s.sb = 0; s.si = -1;
  const items = s.it;
  const tot = s.tt;
  const ds = s.ds;

  let del: { key: RepeatKey; idx: number } | null = null;
  for (const [k, info] of s.le) {
    const g = findKey(s, k);
    if (g >= 0) { info.i = g; continue; }
    if (!s.sp || info.i >= tot || (info.i >= ds && info.i < ds + items.length)) {
      if (info.f && !del) del = { key: k, idx: info.i };
      s.le.delete(k);
    }
  }

  if (s.st) { rmInst(s, s.st.instance); s.st = null; }

  if (s.me && (tot !== prevTot || (!s.sp && items !== prevItems))) {
    s.me.reset(tot, s.sp, s.rs, s.sp ? undefined : prevItems, s.sp ? undefined : items, s.kp);
  }

  let shiftPx = 0;
  let kept = false;
  if (!s.sp && !s.gr && prevAk !== undefined && prevAi >= 0 && items !== prevItems) {
    const ni = findKey(s, prevAk);
    if (ni >= 0) {
      kept = true;
      shiftPx = offOf(s, ni) - prevAo;
      s.ai = ni;
    }
  }

  if (!s.gr && s.rm.size > 0) {
    const byKey = new Map<RepeatKey, RenderedRow>();
    for (const r of s.rm.values()) byKey.set(r.key, r);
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
      else rmInst(s, r.instance);
    }
    s.rm = remapped;
  }

  const past = top > 0 && top >= extent;
  let nextExtent = outer ? totalPx(s) : 0;
  if (outer && (kept || past) && top >= 0 && !activeRail(s, nextExtent)) {
    let target = top > 0 || s.p.an === ANCHOR_END ? max(0, top + (past ? nextExtent - extent : shiftPx)) : 0;
    const prevRm = s.rm;
    const me = s.me;
    reconcileViewport(s, true, true, target);
    if (past && me && vis) {
      for (const r of s.rm.values()) {
        if (r.element) me.recordSize(r.index, layoutHeight(r.element, prevRm.get(r.index) === r ? me.sizeOf(r.index) : -1));
      }
      nextExtent = totalPx(s);
      target = max(0, top + layoutHeight(s.el) - beforeH);
    }
    const railNow = activeRail(s, nextExtent);
    const nearEnd = !past && (extent !== nextExtent || !!me) && top + s.vh >= min(extent, nextExtent);
    // Commit once, after native anchoring has seen the final list extent.
    if ((railNow || target !== top || nearEnd) && outer.scrollTop !== s.oy + target) writeTop(s, target);
    if (railNow) reconcileViewport(s, true, true, target);
  } else {
    if (!s.pi) shiftScroll(s, shiftPx);
    reconcileViewport(s, true, true);
  }
  const sr = s.sr as HTMLElement | null;
  if (s.rh > s.vh && sr && sr.scrollHeight > sr.clientHeight + 2) {
    refreshViewport(s);
    reconcileViewport(s, true);
  }
  if (s.pi) scrollToBottom(s);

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
  if (s.di || s.tt <= 0) return false;
  const jid = ++s.sj;
  const dead = (): boolean => s.di || s.sj !== jid;
  cancelJump(s);
  s.vi = true;
  s.pd = false;
  refreshOrigin(s);
  const ci = max(0, min(s.tt - 1, floor(index)));
  const align = opts.align ?? 'nearest';
  const behavior = opts.behavior ?? 'auto';

  const vh = s.vh;
  const tc = s.gr ? totalCols(s) : 1;
  const tOff = s.gr ? floor(ci / tc) * s.rs : offOf(s, ci);
  const rSz = s.gr ? s.rs : sizeOf(s, ci);
  const tot = totalPx(s);
  const maxS = (t: number): number => max(0, (s.rl ? t : min(t, SAFE_NATIVE_EXTENT_PX)) - vh);
  if (!s.rl && tOff >= SAFE_NATIVE_EXTENT_PX) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      warnOnce('r', `[WebUI] <${s.h.localName}> extent exceeds ${SAFE_NATIVE_EXTENT_PX}px without '@microsoft/webui-framework/virtual/rail.js'. Clamping physical spacer height.`);
    }
    return false;
  }
  const nxt = alignTop(tOff, rSz, vh, align, logicalTop(s), maxS(tot));

  const railRes = activeRail(s, tot)?.scrollToLogical(nxt, vh, tot, tOff, tOff + rSz) ?? null;
  const physTop = railRes ? railRes.physicalScrollTop : nxt;
  const effBeh: ScrollBehavior = railRes?.rebased ? 'instant' : behavior;

  let physLeft: number | undefined;
  if (s.gr && s.p.cs) {
    const colOff = (ci % tc) * s.cs;
    const cl = abs(relLeft(s));
    if (colOff < cl || colOff + s.cs > cl + s.vw) {
      physLeft = max(0, colOff - floor((s.vw - s.cs) / 2));
    }
  }

  const r = s.sr;
  if (writeTop(s, physTop, effBeh, physLeft) && r) {
    if (!await waitSmoothScroll(s, r, max(0, s.oy + physTop), physLeft !== undefined ? max(0, s.ox + physLeft) : undefined) || dead()) {
      return false;
    }
  }

  if (s.p.an === ANCHOR_END) s.pi = ci === s.tt - 1;
  reconcileViewport(s, true);

  if (s.sp && !hasItem(s, ci)) {
    const hi = min(s.tt, ci + 40);
    dispatchRange(s, ci, hi, ci, hi);
    const ok = await new Promise<boolean>((resolve) => { s.sw = { i: ci, r: resolve }; });
    if (!ok || dead()) return false;
  }

  await s.h.$whenRendered();
  if (dead()) return false;

  if (s.me) {
    const ref = offOf(s, ci);
    if (abs(ref - tOff) > 1 || !s.rm.has(ci)) {
      if (!s.rl && ref >= SAFE_NATIVE_EXTENT_PX) return false;
      writeTop(s, alignTop(ref, sizeOf(s, ci), vh, align, logicalTop(s), maxS(totalPx(s))));
      reconcileViewport(s, true);
      await s.h.$whenRendered();
      if (dead()) return false;
    }
  }

  const row = s.rm.get(ci);
  if (opts.focus && row) focusRowElement(row.element, s.el);
  return Boolean(row);
}

function disposeState(s: VState): void {
  if (s.di) return;
  s.di = true;
  detach(s);
  s.me?.dispose();
  s.me = null;
  if (s.gr) gridStrategy!.dispose(s.el, s.gw);
  s.rm.clear();
  s.le.clear();
  if (s.st) { rmInst(s, s.st.instance); s.st = null; }
  s.pr?.remove(); s.pr = null;
  for (const g of s.gs) g.remove();
  s.gs.length = 0;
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
    $ur: origUpdateRepeat,
    $disposeInstance: origDisposeInstance,
    $primeSSRStateForDeferral: origPrimeDeferral,
    connectedCallback: origConnected,
    disconnectedCallback: origDisconnected,
  } = proto;

  const metaStack: TemplateBlockMeta[] = [];
  const snap = (h: VirtualHostElement): void => snapshotSeeds(h.shadowRoot ?? h, h.ownerDocument);

  proto.$primeSSRStateForDeferral = function (this: VirtualHostElement) {
    origPrimeDeferral.call(this);
    snap(this);
  };

  const resolveAnc = (plan: VirtualPlanV1, elements: readonly (Node | undefined)[]): HTMLElement | null =>
    Array.isArray(plan.sr) ? ((elements[plan.sr[0]] as HTMLElement | undefined) ?? null) : null;

  proto.$hydrate = function (this: VirtualHostElement, ssrRoot, meta, scope, rs, re) {
    metaStack.push(meta);
    try { return origHydrate.call(this, ssrRoot, meta, scope, rs, re); }
    finally { metaStack.pop(); snap(this); }
  };

  proto.$hydrateRepeats = function (this: VirtualHostElement, instance, repeats, context) {
    const plans = metaStack[metaStack.length - 1]?.vp;
    if (!plans?.length) { origHydrateRepeats.call(this, instance, repeats, context); return; }

    const [ctxRoot, ctxIndex, ctxStart, ctxEnd, ctxStale] = context as readonly [
      Node,
      { elements: readonly (Node | undefined)[]; repeats: { start: Comment; items: Comment[]; end: Comment | null }[] },
      Node | undefined,
      Node | null,
      Node[],
    ];
    const markers = ctxIndex.repeats.length === repeats.length ? ctxIndex.repeats : null;
    const paths = (instance.fragment ?? this.$meta)?.p;

    for (let i = 0; i < repeats.length; i++) {
      const plan = plans.find((p) => p.r === i);
      if (!plan) {
        const tmp: TemplateInstance = { ...instance, repeats: [] };
        origHydrateRepeats.call(this, tmp, [repeats[i]], [
          ctxRoot,
          { ...ctxIndex, repeats: markers ? [markers[i]] : [] },
          ctxStart,
          ctxEnd,
          ctxStale,
        ]);
        instance.repeats[i] = tmp.repeats[0];
        continue;
      }
      const [collectionRef, itemVar, blockIndex, , keyPathRef] = repeats[i];
      const collection = paths![collectionRef];
      const marker = markers?.[i] ?? null;
      const bm = this.$block(blockIndex, instance.fragment);
      const anchor = marker?.start ?? this.ownerDocument.createComment('');
      const el = (anchor.parentNode ?? ctxRoot) as HTMLElement;
      const binding: RepeatBinding = {
        collection, itemVar, blockIndex, container: el, start: anchor,
        scope: instance.scope, owner: instance, instances: [], synced: true,
      };
      if (keyPathRef !== undefined) {
        binding.keyState = createRepeatKeyState(paths![keyPathRef]);
      }
      instance.repeats[i] = binding;

      if (bm && el.nodeType === 1) {
        adoptSSR(createState(this, binding, plan, el, resolveAnc(plan, ctxIndex.elements)), bm, marker, consumeRepeatSeed(anchor, marker?.end ?? null), ctxStale);
      }
    }
  };

  proto.$wireStructuralSlots = function (this: VirtualHostElement, instance, meta, elements, pending, count) {
    const res = origWireStructural.call(this, instance, meta, elements, pending, count);
    const plans = meta.vp;
    if (!plans?.length) return res;
    for (const plan of plans) {
      const binding = instance.repeats[plan.r];
      if (!binding?.container) continue;
      const anc = resolveAnc(plan, elements);
      bindingStates.set(binding, null);
      queueMicrotask(() => {
        if (!bindingStates.has(binding) || binding.container?.nodeType !== 1 || !this.isConnected) return;
        syncData(createState(this, binding, plan, binding.container as HTMLElement, anc));
      });
    }
    return res;
  };

  proto.$ur = function (this: VirtualHostElement, binding, full) {
    const st = bindingStates.get(binding);
    if (st !== undefined) {
      if (st) syncData(st);
      return;
    }
    origUpdateRepeat.call(this, binding, full);
  };

  proto.$disposeInstance = function (this: VirtualHostElement, root, removeNodes, retain) {
    const stack: TemplateInstance[] = [root];
    while (stack.length) {
      const inst = stack.pop()!;
      for (const rep of inst.repeats) {
        const st = bindingStates.get(rep);
        if (st) disposeState(st);
        else { bindingStates.delete(rep); stack.push(...rep.instances); }
      }
      for (const slot of inst.conds) if (slot && 'meta' in slot) stack.push(slot);
    }
    origDisposeInstance.call(this, root, removeNodes, retain);
  };

  proto.connectedCallback = function (this: VirtualHostElement) {
    origConnected.call(this);
    hostStates.get(this)?.forEach((s) => {
      if (s.su && !s.di) {
        s.su = false;
        attach(s);
        if (s.sv > 0) { writeTop(s, s.sv); if (relTop(s) > 0) s.sv = 0; }
        reconcileViewport(s, true);
      }
    });
  };

  proto.disconnectedCallback = function (this: VirtualHostElement) {
    hostStates.get(this)?.forEach((s) => {
      if (!s.su && !s.di) { s.su = true; s.sv = logicalTop(s, relTop(s) || s.lt); detach(s); }
    });
    origDisconnected.call(this);
  };

  const jump = (host: VirtualHostElement, val: RepeatKey, byKey: boolean, opts?: VirtualScrollToOptions): Promise<boolean> => {
    const states = hostStates.get(host);
    if (states) {
      let i = 0;
      for (const s of states) {
        const tgt = opts?.target;
        if (tgt === undefined || (typeof tgt === 'number' ? i === tgt : s.el === tgt || s.an === tgt)) {
          if (!byKey) return scrollToIdx(s, val as number, opts);
          if (s.di) break;
          for (const r of s.rm.values()) if (r.key === val) return scrollToIdx(s, r.index, opts);
          const g = findKey(s, val);
          return g >= 0 ? scrollToIdx(s, g, opts) : Promise.resolve(false);
        }
        i++;
      }
    }
    return Promise.resolve(false);
  };

  proto.$scrollToIndex = function (this: VirtualHostElement, index, opts) { return jump(this, index, false, opts); };
  proto.$scrollToKey = function (this: VirtualHostElement, key, opts) { return jump(this, key, true, opts); };
}

installRenderCompletionRuntime();
installVirtualRuntime();
