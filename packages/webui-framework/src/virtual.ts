// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in virtualized `<for>` runtime for Build-time AOT Client JS
 * (`@microsoft/webui-framework/aot-virtual.js`).
 *
 * Completely decoupled from the interpreted `TemplateElement` runtime so
 * AOT apps using virtualized lists/tables/grids pull zero interpreted code
 * while apps without virtualized lists tree-shake this module completely.
 *
 * Supports:
 * - Fixed 1D (`m === 0`), Measured 1D (`m === 1`, Fenwick tree + ResizeObserver),
 *   and 2D uniform grid (`m === 2`)
 * - Segmented rail clamping beyond `SAFE_NATIVE_EXTENT_PX` (8M px)
 * - Sparse remote windowing (`virtual-count`, `virtual-start`, `virtual-range`)
 * - Block, list, table-body (`<tr colspan>`), and grid-2d inert spacers
 * - SSR seed adoption without DOM flash
 * - Programmatic `$scrollToIndex` and `$scrollToKey`
 */

import { dotWalk } from './element/path.js';
import type { SSRRepeatRange } from './element/markers.js';
import type {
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
import { _mv } from './element/dom.js';
import { setAotVirtualEngine } from './virtual-contract.js';
import type {
  AotGeneralRepeat,
  AotHost,
  AotKey,
  AotLeafRow,
  AotRepeat,
  AotView,
} from './element/aot-types.js';

export const SAFE_NATIVE_EXTENT_PX = 8_000_000;
const DEFAULT_REST_OVERSCAN = 2;
const MAX_EXPLICIT_OVERSCAN = 64;
const FLAG_IS_ARIA_GRID = 8;
const MODE_MEASURED = 1;
const MODE_GRID = 2;
const ANCHOR_END = 1;
const CONTAINER_LIST = 1;
const CONTAINER_TABLE_BODY = 2;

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

export type { VirtualRangeDetail, VirtualScrollToOptions };

const styledRoots = new WeakSet<Node>();
const sharedSheets = new WeakMap<Document, CSSStyleSheet>();
const savedSeeds = new WeakMap<Element, VirtualSeedV1>();
const hostStates = new WeakMap<AotHost, Set<AotVirtualState>>();
const SEMANTIC_POS_ROLES = new Set(['option', 'listitem', 'article']);

// ── Compact O(log N) Deviation Fenwick Tree (Measured 1D) ───────────

class DeviationBit {
  private bit: Float64Array;
  private n: number;
  private est: number;
  private hi: number;

  constructor(count: number, estimate: number) {
    this.n = Math.max(0, count);
    this.est = Math.max(1, estimate);
    this.bit = new Float64Array(this.n + 1);
    let h = 1;
    while ((h << 1) <= this.n) h <<= 1;
    this.hi = this.n ? h : 0;
  }

  resize(count: number, estimate: number): void {
    const nextN = Math.max(0, count);
    const nextEst = Math.max(1, estimate);
    if (nextN === this.n && nextEst === this.est) return;
    const prev = this.bit;
    const prevN = this.n;
    const prevEst = this.est;
    this.n = nextN;
    this.est = nextEst;
    this.bit = new Float64Array(nextN + 1);
    let h = 1;
    while ((h << 1) <= nextN) h <<= 1;
    this.hi = nextN ? h : 0;
    const keep = Math.min(prevN, nextN);
    if (keep > 0 && prevEst === nextEst) {
      // Preserve previously measured deviations for surviving prefix rows.
      for (let i = 0; i < keep; i++) {
        const d = this.readPoint(prev, i);
        if (d) this.add(i, d);
      }
    }
  }

  private readPoint(arr: Float64Array, i: number): number {
    let sum = arr[i + 1];
    const z = (i + 1) - ((i + 1) & -(i + 1));
    for (let j = i; j > z; j -= j & -j) sum -= arr[j];
    return sum;
  }

  private add(i: number, delta: number): void {
    for (let j = i + 1; j <= this.n; j += j & -j) this.bit[j] += delta;
  }

  setSize(index: number, actualPx: number): number {
    if (index < 0 || index >= this.n || !Number.isFinite(actualPx) || actualPx <= 0) return 0;
    const curDev = this.readPoint(this.bit, index);
    const nextDev = actualPx - this.est;
    const delta = nextDev - curDev;
    if (Math.abs(delta) < 0.5) return 0;
    this.add(index, delta);
    return delta;
  }

  offset(index: number): number {
    const clamped = Math.max(0, Math.min(index, this.n));
    let sum = clamped * this.est;
    for (let j = clamped; j > 0; j -= j & -j) sum += this.bit[j];
    return sum;
  }

  size(index: number): number {
    if (index < 0 || index >= this.n) return this.est;
    return this.est + this.readPoint(this.bit, index);
  }

  total(): number {
    return this.offset(this.n);
  }

  indexAt(offsetPx: number): number {
    if (this.n <= 0 || offsetPx <= 0) return 0;
    let idx = 0;
    let acc = 0;
    for (let step = this.hi; step > 0; step >>= 1) {
      const next = idx + step;
      if (next <= this.n) {
        const cand = acc + step * this.est + this.bit[next];
        if (cand <= offsetPx) {
          idx = next;
          acc = cand;
        }
      }
    }
    return Math.min(idx, this.n - 1);
  }
}

// ── DOM, CSS, Spacer & Unit Helpers ─────────────────────────────────

function ensureBaseCss(el: Element): void {
  let root: Node = el;
  while (root.parentNode) root = root.parentNode;
  if (styledRoots.has(root)) return;
  styledRoots.add(root);
  const doc = el.ownerDocument;
  if (typeof CSSStyleSheet !== 'undefined' && 'adoptedStyleSheets' in root) {
    let sheet = sharedSheets.get(doc);
    if (!sheet) {
      sheet = new CSSStyleSheet();
      sheet.replaceSync(VIRTUAL_BASE_CSS);
      sharedSheets.set(doc, sheet);
    }
    const target = root as Document | ShadowRoot;
    if (!target.adoptedStyleSheets.includes(sheet)) {
      target.adoptedStyleSheets = [...target.adoptedStyleSheets, sheet];
    }
    return;
  }
  const style = doc.createElement('style');
  style.textContent = VIRTUAL_BASE_CSS;
  if (root === doc) (doc.head ?? doc.documentElement).appendChild(style);
  else (root as ShadowRoot).appendChild(style);
}

function createSpacer(
  doc: Document,
  plan: VirtualPlanV1,
  token: 'start' | 'end' | 'gap' | 'grid-start' | 'grid-end',
): HTMLElement {
  const el = doc.createElement(
    plan.ck === CONTAINER_LIST ? 'li' : plan.ck === CONTAINER_TABLE_BODY ? 'tr' : 'div',
  );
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

function setSpacerPx(spacer: HTMLElement, containerKind: number, px: number): void {
  const target = (containerKind === CONTAINER_TABLE_BODY ? spacer.firstElementChild : spacer) as HTMLElement | null;
  if (!target) return;
  const h = `${px > 0 ? Math.round(px * 100) / 100 : 0}px`;
  if (target.style.blockSize !== h) target.style.blockSize = h;
  spacer.removeAttribute('data-wv-s');
}

function resolveUnitPx(container: Element, value: number, unit?: string): number {
  if (!unit || unit === 'px') return Math.max(1, value);
  const view = container.ownerDocument.defaultView;
  if (!view) return Math.max(1, value);
  if (unit === 'rem') {
    const fs = parseFloat(view.getComputedStyle(container.ownerDocument.documentElement).fontSize) || 16;
    return Math.max(1, value * fs);
  }
  if (unit === 'em') {
    const fs = parseFloat(view.getComputedStyle(container).fontSize) || 16;
    return Math.max(1, value * fs);
  }
  if (unit === 'vh') return Math.max(1, (value * (view.innerHeight || 600)) / 100);
  if (unit === 'vw') return Math.max(1, (value * (view.innerWidth || 800)) / 100);
  return Math.max(1, value);
}

function resolveScrollRoot(
  container: Element,
  rep: AotRepeat,
  plan: VirtualPlanV1,
): Element | Window {
  if (plan.sr === 1) return container.ownerDocument.defaultView ?? container;
  if (typeof plan.sr === 'string') {
    let cur: Node | null = container;
    while (cur) {
      if (cur.nodeType === 1 && (cur as Element).id === plan.sr) return cur as Element;
      cur = cur.parentNode ?? ((cur as ShadowRoot).host ?? null);
    }
    const byId = container.ownerDocument.getElementById(plan.sr);
    if (byId) return byId;
  }
  if (Array.isArray(plan.sr) && rep.vs) return rep.vs;
  return container;
}

function readHostPath(host: AotHost, path: string): unknown {
  const rec = host as unknown as Record<string, unknown>;
  const rootEnd = path.indexOf('.');
  const root = rootEnd < 0 ? path : path.slice(0, rootEnd);
  const base = host.$a(root) ? rec[root] : host.$ts?.[root];
  return rootEnd < 0 ? base : dotWalk(base, path, rootEnd + 1);
}

function entryFirstElement(rep: AotRepeat, entry: AotLeafRow | AotView): Element | null {
  if (rep.f === 0) return (entry as AotLeafRow).n;
  const nodes = (entry as AotView).n;
  for (let i = 0; i < nodes.length; i++) if (nodes[i].nodeType === 1) return nodes[i] as Element;
  return null;
}

function entryKey(rep: AotRepeat, item: unknown, logicalIndex: number): AotKey {
  if (rep.k) {
    try {
      const k = rep.k(item);
      if (typeof k === 'string' || Number.isFinite(k)) return k as AotKey;
    } catch { /* fall through to positional index */ }
  }
  return logicalIndex;
}

function setAttrIfDiff(el: Element, name: string, value: string): void {
  if (el.getAttribute(name) !== value) el.setAttribute(name, value);
}

function applyRowAria(
  container: Element,
  el: Element | null,
  logicalIndex: number,
  total: number,
  plan: VirtualPlanV1,
  colIndex?: number,
): void {
  if (!el) return;
  const role = el.getAttribute('role') ?? '';
  const isTable = plan.ck === CONTAINER_TABLE_BODY;
  const isAriaGrid = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;
  if (isTable || isAriaGrid || role === 'row') {
    setAttrIfDiff(el, 'aria-rowindex', String(logicalIndex + 1));
    if (colIndex !== undefined) setAttrIfDiff(el, 'aria-colindex', String(colIndex + 1));
    return;
  }
  if (plan.ck === CONTAINER_LIST || SEMANTIC_POS_ROLES.has(role) || container.getAttribute('role') === 'listbox') {
    setAttrIfDiff(el, 'aria-setsize', String(total));
    setAttrIfDiff(el, 'aria-posinset', String(logicalIndex + 1));
  }
}

// ── Per-Repeat Virtualizer State ────────────────────────────────────

interface ActiveRow {
  index: number;
  key: AotKey;
  entry: AotLeafRow | AotView;
  el: Element | null;
}

class AotVirtualState {
  readonly host: AotHost;
  readonly rep: AotRepeat;
  readonly plan: VirtualPlanV1;
  readonly container: Element;
  readonly tableEl: Element | null;
  readonly authoredAriaRowCount: boolean;
  readonly scrollRoot: Element | Window;
  readonly topSpacer: HTMLElement;
  readonly bottomSpacer: HTMLElement;
  readonly overscan: number;
  readonly bit: DeviationBit | null;
  readonly ro: ResizeObserver | null;
  readonly elToIndex = new WeakMap<Element, number>();

  items: readonly unknown[] = [];
  rows: ActiveRow[] = [];
  stickyRow: ActiveRow | null = null;
  gapSpacer: HTMLElement | null = null;
  rowPitchPx: number;
  colPitchPx: number;
  totalCount = 0;
  windowStart = 0;
  colCount = 1;
  lastRangeStart = -1;
  lastRangeEnd = -1;
  lastColStart = -1;
  lastColEnd = -1;
  lastScrollTop = 0;
  lastScrollLeft = 0;
  cachedViewportH = 0;
  cachedViewportW = 0;
  hasMetrics = false;
  rafId = 0;
  anchoredEndInit = false;
  disposed = false;

  private readonly onScroll = (): void => {
    if (this.disposed || this.rafId) return;
    const raf = this.container.ownerDocument.defaultView?.requestAnimationFrame;
    if (raf) {
      this.rafId = raf(() => {
        this.rafId = 0;
        if (!this.disposed) this.renderWindow(false);
      });
    } else {
      this.renderWindow(false);
    }
  };

  constructor(
    host: AotHost,
    rep: AotRepeat,
    plan: VirtualPlanV1,
    container: Element,
    existingTop?: HTMLElement,
    existingBottom?: HTMLElement,
  ) {
    this.host = host;
    this.rep = rep;
    this.plan = plan;
    this.container = container;
    this.overscan = Math.min(
      MAX_EXPLICIT_OVERSCAN,
      Math.max(0, plan.ov ?? DEFAULT_REST_OVERSCAN),
    );
    this.rowPitchPx = resolveUnitPx(container, plan.rs, plan.ru);
    this.colPitchPx = plan.cs ? resolveUnitPx(container, plan.cs, plan.cu) : 0;
    this.scrollRoot = resolveScrollRoot(container, rep, plan);
    ensureBaseCss(container);
    this.tableEl = plan.ck === CONTAINER_TABLE_BODY && container.parentElement?.localName === 'table'
      ? container.parentElement
      : null;
    this.authoredAriaRowCount = !!this.tableEl?.hasAttribute('aria-rowcount');
    setAttrIfDiff(container, 'data-wv-list', '');
    if (this.tableEl) setAttrIfDiff(this.tableEl, 'data-wv-table', '');

    const doc = container.ownerDocument;
    const isGrid = plan.m === MODE_GRID;
    this.topSpacer = existingTop ?? createSpacer(doc, plan, isGrid ? 'grid-start' : 'start');
    this.bottomSpacer = existingBottom ?? createSpacer(doc, plan, isGrid ? 'grid-end' : 'end');
    if (rep.a?.parentNode === container) {
      if (!existingTop) container.insertBefore(this.topSpacer, rep.a.nextSibling);
      if (!existingBottom) container.insertBefore(this.bottomSpacer, this.topSpacer.nextSibling);
    }

    this.bit = plan.m === MODE_MEASURED ? new DeviationBit(0, this.rowPitchPx) : null;
    if (this.bit && typeof ResizeObserver !== 'undefined') {
      this.ro = new ResizeObserver((entries) => {
        if (this.disposed || !this.bit) return;
        let changed = false;
        let scrollDelta = 0;
        const topIdx = this.rows.length ? this.rows[0].index : 0;
        for (let i = 0; i < entries.length; i++) {
          const entry = entries[i];
          const idx = this.elToIndex.get(entry.target);
          if (idx === undefined) continue;
          const h = entry.borderBoxSize?.[0]?.blockSize
            ?? (entry.target as HTMLElement).offsetHeight
            ?? entry.contentRect.height;
          const d = this.bit.setSize(idx, h);
          if (d) {
            changed = true;
            if (idx < topIdx) scrollDelta += d;
          }
        }
        if (changed) {
          if (scrollDelta && this.scrollRoot !== this.container.ownerDocument.defaultView) {
            (this.scrollRoot as Element).scrollTop += scrollDelta;
          }
          this.renderWindow(false);
        }
      });
    } else {
      this.ro = null;
    }

    this.scrollRoot.addEventListener('scroll', this.onScroll, { passive: true });
    if (this.scrollRoot === doc.defaultView) {
      this.scrollRoot.addEventListener('resize', this.onScroll, { passive: true });
    }

    let set = hostStates.get(host);
    if (!set) hostStates.set(host, set = new Set());
    set.add(this);
  }

  private getViewportMetrics(useCached = false): { scrollTop: number; viewportH: number; scrollLeft: number; viewportW: number } {
    if (useCached && this.hasMetrics) {
      let scrollTop = this.lastScrollTop;
      if (this.scrollRoot === this.container) {
        const maxPhys = Math.max(0, Math.min(this.totalLogicalPx(), SAFE_NATIVE_EXTENT_PX) - this.cachedViewportH);
        if (scrollTop > maxPhys) scrollTop = maxPhys;
      }
      return {
        scrollTop,
        viewportH: this.cachedViewportH,
        scrollLeft: this.lastScrollLeft,
        viewportW: this.cachedViewportW,
      };
    }
    const win = this.container.ownerDocument.defaultView;
    let metrics: { scrollTop: number; viewportH: number; scrollLeft: number; viewportW: number };
    if (this.scrollRoot === win && win) {
      const rect = this.container.getBoundingClientRect();
      metrics = {
        scrollTop: Math.max(0, -rect.top),
        viewportH: Math.max(1, win.innerHeight || 600),
        scrollLeft: Math.max(0, -rect.left),
        viewportW: Math.max(1, win.innerWidth || 800),
      };
    } else {
      const el = this.scrollRoot as HTMLElement;
      const viewportH = el.clientHeight || parseFloat(win?.getComputedStyle(el).height ?? '') || 400;
      const viewportW = el.clientWidth || parseFloat(win?.getComputedStyle(el).width ?? '') || 600;
      metrics = {
        scrollTop: Math.max(0, el.scrollTop),
        viewportH: Math.max(1, viewportH),
        scrollLeft: Math.max(0, el.scrollLeft),
        viewportW: Math.max(1, viewportW),
      };
    }
    this.lastScrollTop = metrics.scrollTop;
    this.lastScrollLeft = metrics.scrollLeft;
    this.cachedViewportH = metrics.viewportH;
    this.cachedViewportW = metrics.viewportW;
    this.hasMetrics = true;
    return metrics;
  }

  private setScrollTop(px: number): void {
    const win = this.container.ownerDocument.defaultView;
    const clamped = Math.max(0, px);
    this.lastScrollTop = clamped;
    if (this.scrollRoot === win && win) {
      const top = this.container.getBoundingClientRect().top + win.scrollY + clamped;
      win.scrollTo({ top });
    } else {
      (this.scrollRoot as Element).scrollTop = clamped;
    }
  }

  private readTotalCount(items: readonly unknown[]): number {
    if (this.plan.ct) {
      const raw = readHostPath(this.host, this.plan.ct);
      if (typeof raw === 'number' && Number.isFinite(raw) && raw >= 0) return Math.floor(raw);
    }
    return items.length;
  }

  private readWindowStart(): number {
    if (this.plan.st) {
      const raw = readHostPath(this.host, this.plan.st);
      if (typeof raw === 'number' && Number.isFinite(raw) && raw >= 0) return Math.floor(raw);
    }
    return 0;
  }

  private readColCount(): number {
    const cp = this.plan.cp;
    if (typeof cp === 'number' && cp > 0) return Math.floor(cp);
    if (typeof cp === 'string') {
      const raw = readHostPath(this.host, cp);
      if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) return Math.floor(raw);
    }
    return 1;
  }

  private rowCount(): number {
    if (this.plan.m === MODE_GRID) {
      const cols = Math.max(1, this.colCount);
      return Math.ceil(this.totalCount / cols);
    }
    return this.totalCount;
  }

  private totalLogicalPx(): number {
    const rc = this.rowCount();
    return this.bit ? this.bit.total() : rc * this.rowPitchPx;
  }

  private logicalOffsetOf(rowIdx: number): number {
    return this.bit ? this.bit.offset(rowIdx) : rowIdx * this.rowPitchPx;
  }

  private rowIndexAt(logicalScrollTop: number): number {
    const rc = this.rowCount();
    if (rc <= 0 || logicalScrollTop <= 0) return 0;
    if (this.bit) return this.bit.indexAt(logicalScrollTop);
    return Math.min(rc - 1, Math.floor(logicalScrollTop / this.rowPitchPx));
  }

  sync(items: readonly unknown[], full?: boolean): void {
    this.items = items;
    this.rowPitchPx = resolveUnitPx(this.container, this.plan.rs, this.plan.ru);
    if (this.plan.cs) this.colPitchPx = resolveUnitPx(this.container, this.plan.cs, this.plan.cu);
    this.totalCount = this.readTotalCount(items);
    this.windowStart = this.readWindowStart();
    this.colCount = this.plan.m === MODE_GRID ? this.readColCount() : 1;
    if (this.bit) this.bit.resize(this.rowCount(), this.rowPitchPx);

    // Update container ARIA counts for tables / ARIA grids.
    if (this.plan.ck === CONTAINER_TABLE_BODY || (this.plan.fl & FLAG_IS_ARIA_GRID)) {
      const ariaTarget = this.plan.ck === CONTAINER_TABLE_BODY
        ? (this.container.parentElement ?? this.container)
        : this.container;
      if (!(this.plan.ck === CONTAINER_TABLE_BODY && this.authoredAriaRowCount)) {
        setAttrIfDiff(ariaTarget, 'aria-rowcount', String(this.rowCount()));
      }
      if (this.plan.m === MODE_GRID) {
        setAttrIfDiff(ariaTarget, 'aria-colcount', String(this.colCount));
      }
    }

    let initialEndScroll: number | undefined;
    if (this.plan.an === ANCHOR_END && !this.anchoredEndInit && this.totalCount > 0) {
      this.anchoredEndInit = true;
      const totalPx = this.totalLogicalPx();
      const { viewportH } = this.getViewportMetrics();
      if (totalPx > viewportH) initialEndScroll = Math.min(totalPx, SAFE_NATIVE_EXTENT_PX) - viewportH;
    }

    this.renderWindow(!!full, initialEndScroll, !this.rafId && initialEndScroll === undefined);
    if (initialEndScroll !== undefined) this.setScrollTop(initialEndScroll);
  }

  renderWindow(full: boolean, overrideScrollTop?: number, useCachedMetrics = false): void {
    if (this.disposed) return;
    const rc = this.rowCount();
    const metrics = this.getViewportMetrics(useCachedMetrics);
    const scrollTop = overrideScrollTop ?? metrics.scrollTop;
    const { viewportH, scrollLeft, viewportW } = metrics;
    const totalLogical = this.totalLogicalPx();

    // Map physical scroll position to logical offset when clamping huge datasets to 8M px.
    let logicalScrollTop = scrollTop;
    let railScale = 1;
    if (totalLogical > SAFE_NATIVE_EXTENT_PX) {
      const maxPhys = Math.max(1, SAFE_NATIVE_EXTENT_PX - viewportH);
      const maxLog = Math.max(1, totalLogical - viewportH);
      const ratio = Math.min(1, scrollTop / maxPhys);
      logicalScrollTop = ratio * maxLog;
      railScale = SAFE_NATIVE_EXTENT_PX / totalLogical;
    }

    let visStartRow = 0;
    let visEndRow = 0;
    let startRow = 0;
    let endRow = 0;
    if (rc > 0) {
      visStartRow = this.rowIndexAt(logicalScrollTop);
      visEndRow = Math.min(rc, this.rowIndexAt(logicalScrollTop + viewportH) + 1);
      startRow = Math.max(0, visStartRow - this.overscan);
      endRow = Math.min(rc, visEndRow + this.overscan);
    }

    let colStart = 0;
    let colEnd = this.colCount;
    if (this.plan.m === MODE_GRID && this.colPitchPx > 0 && this.colCount > 1) {
      const cVisStart = Math.floor(scrollLeft / this.colPitchPx);
      const cVisEnd = Math.ceil((scrollLeft + viewportW) / this.colPitchPx);
      colStart = Math.max(0, cVisStart - 1);
      colEnd = Math.min(this.colCount, cVisEnd + 1);
      const htmlContainer = this.container as HTMLElement;
      htmlContainer.style.paddingInlineStart = `${colStart * this.colPitchPx}px`;
      htmlContainer.style.paddingInlineEnd = `${Math.max(0, this.colCount - colEnd) * this.colPitchPx}px`;
    }

    // Find most recent `virtual-sticky` row strictly above the rendered window.
    const stickyFn = this.plan.m !== MODE_GRID && !this.plan.ct ? this.rep.vsk : undefined;
    let stickyIdx = -1;
    if (stickyFn && startRow > 0) {
      const iv = this.rep.f === 1 ? this.rep.iv : '';
      const probe = { n: iv, v: undefined as unknown, p: this.rep.s };
      const lim = Math.min(startRow, this.items.length);
      for (let i = lim - 1; i >= 0; i--) {
        probe.v = this.items[i];
        if (stickyFn(this.host, probe)) { stickyIdx = i; break; }
      }
    }

    const firstOffsetIdx = stickyIdx >= 0 ? stickyIdx : startRow;
    const topPx = this.logicalOffsetOf(firstOffsetIdx) * railScale;
    const bottomPx = Math.max(0, totalLogical - this.logicalOffsetOf(endRow)) * railScale;
    setSpacerPx(this.topSpacer, this.plan.ck, topPx);
    setSpacerPx(this.bottomSpacer, this.plan.ck, bottomPx);

    // Build desired logical item indices for the active window.
    const desiredIndices: number[] = [];
    if (this.plan.m === MODE_GRID) {
      for (let r = startRow; r < endRow; r++) {
        for (let c = colStart; c < colEnd; c++) {
          const idx = r * this.colCount + c;
          if (idx < this.totalCount) desiredIndices.push(idx);
        }
      }
    } else {
      for (let i = startRow; i < endRow; i++) desiredIndices.push(i);
    }

    // Reconcile rendered rows against existing active rows (including prior sticky row for seamless reuse).
    const existingByKey = new Map<AotKey, ActiveRow>();
    if (this.stickyRow) existingByKey.set(this.stickyRow.key, this.stickyRow);
    for (let i = 0; i < this.rows.length; i++) existingByKey.set(this.rows[i].key, this.rows[i]);

    const nextRows: ActiveRow[] = [];
    const dirtyGeneral: AotView[] = [];
    const rep = this.rep;
    const items = this.items;
    const winStart = this.windowStart;

    let nextSticky: ActiveRow | null = null;
    if (stickyIdx >= 0 && stickyIdx < items.length) {
      const sItem = items[stickyIdx];
      const sKey = entryKey(rep, sItem, stickyIdx);
      const prev = existingByKey.get(sKey);
      if (prev) {
        existingByKey.delete(sKey);
        prev.index = stickyIdx;
        if (rebindEntry(rep, prev.entry, sItem, full) && rep.f === 1) {
          dirtyGeneral.push(prev.entry as AotView);
        }
        nextSticky = prev;
      } else {
        const entry = createEntry(this.host, rep, sItem, this.container);
        nextSticky = { index: stickyIdx, key: sKey, entry, el: entryFirstElement(rep, entry) };
      }
    }

    for (let i = 0; i < desiredIndices.length; i++) {
      const logicalIdx = desiredIndices[i];
      const localIdx = logicalIdx - winStart;
      if (localIdx < 0 || localIdx >= items.length) continue;
      const item = items[localIdx];
      const key = entryKey(rep, item, logicalIdx);
      const prev = existingByKey.get(key);
      if (prev) {
        existingByKey.delete(key);
        prev.index = logicalIdx;
        if (rebindEntry(rep, prev.entry, item, full) && rep.f === 1) {
          dirtyGeneral.push(prev.entry as AotView);
        }
        nextRows.push(prev);
      } else {
        const entry = createEntry(this.host, rep, item, this.container);
        const el = entryFirstElement(rep, entry);
        nextRows.push({ index: logicalIdx, key, entry, el });
      }
    }

    // Remove rows that left the viewport window.
    for (const stale of existingByKey.values()) {
      if (stale.el) {
        this.ro?.unobserve(stale.el);
        this.elToIndex.delete(stale.el);
      }
      removeEntry(this.host, rep, stale.entry);
    }

    // Ensure topSpacer sits immediately after the repeat anchor.
    const anchorNext = rep.a?.parentNode === this.container ? rep.a.nextSibling : this.container.firstChild;
    if (this.topSpacer.parentNode !== this.container || this.topSpacer !== anchorNext) {
      _mv(this.container, this.topSpacer, anchorNext);
    }

    // Place / order active rows strictly between topSpacer and bottomSpacer.
    let ref: Node = this.bottomSpacer;
    for (let i = nextRows.length - 1; i >= 0; i--) {
      const row = nextRows[i];
      if (rep.f === 0) {
        const node = (row.entry as AotLeafRow).n;
        if (node.parentNode !== this.container || node.nextSibling !== ref) {
          _mv(this.container, node, ref);
        }
        ref = node;
      } else {
        const view = row.entry as AotView;
        const first = view.n[0];
        if (first && (first.parentNode !== this.container || lastViewNode(view)?.nextSibling !== ref)) {
          insertViewBefore(this.host, ref, this.container, view);
        }
        if (first) ref = first;
      }
      if (row.el) {
        const colIdx = this.plan.m === MODE_GRID ? row.index % this.colCount : undefined;
        applyRowAria(this.container, row.el, row.index, this.totalCount, this.plan, colIdx);
        if (this.ro) {
          const prevIdx = this.elToIndex.get(row.el);
          this.elToIndex.set(row.el, row.index);
          if (prevIdx === undefined) this.ro.observe(row.el, { box: 'border-box' });
        }
      }
    }

    // Place optional sticky row + gap spacer immediately before the window rows.
    if (nextSticky) {
      const gapPx = Math.max(0, this.logicalOffsetOf(startRow) - this.logicalOffsetOf(nextSticky.index + 1)) * railScale;
      if (gapPx > 0) {
        const gap = this.gapSpacer ?? (this.gapSpacer = createSpacer(this.container.ownerDocument, this.plan, 'gap'));
        setSpacerPx(gap, this.plan.ck, gapPx);
        if (gap.parentNode !== this.container || gap.nextSibling !== ref) {
          _mv(this.container, gap, ref);
        }
        ref = gap;
      } else if (this.gapSpacer?.parentNode) {
        this.gapSpacer.remove();
      }
      if (rep.f === 0) {
        const node = (nextSticky.entry as AotLeafRow).n;
        if (node.parentNode !== this.container || node.nextSibling !== ref) {
          _mv(this.container, node, ref);
        }
      } else {
        const view = nextSticky.entry as AotView;
        const first = view.n[0];
        if (first && (first.parentNode !== this.container || lastViewNode(view)?.nextSibling !== ref)) {
          insertViewBefore(this.host, ref, this.container, view);
        }
      }
      if (nextSticky.el) {
        applyRowAria(this.container, nextSticky.el, nextSticky.index, this.totalCount, this.plan);
      }
    } else if (this.gapSpacer?.parentNode) {
      this.gapSpacer.remove();
    }
    this.stickyRow = nextSticky;

    if (dirtyGeneral.length && rep.f === 1) {
      for (let i = 0; i < dirtyGeneral.length; i++) {
        flushGeneralEntry(this.host, rep as AotGeneralRepeat, dirtyGeneral[i]);
      }
    }

    this.rows = nextRows;
    // Mirror active entries into `rep.rs` and sticky view into `rep.vst` so `_dr` / `_rc` / `lastViewNode` stay consistent.
    if (rep.f === 1) rep.vst = nextSticky ? (nextSticky.entry as AotView) : undefined;
    const rs = rep.rs as (AotLeafRow | AotView)[];
    rs.length = nextRows.length;
    for (let i = 0; i < nextRows.length; i++) rs[i] = nextRows[i].entry;

    // Emit `virtual-range` event & optional `@virtual-range` handler with compiled arguments.
    if (
      startRow !== this.lastRangeStart
      || endRow !== this.lastRangeEnd
      || colStart !== this.lastColStart
      || colEnd !== this.lastColEnd
    ) {
      this.lastRangeStart = startRow;
      this.lastRangeEnd = endRow;
      this.lastColStart = colStart;
      this.lastColEnd = colEnd;
      const detail: VirtualRangeDetail = this.plan.m === MODE_GRID
        ? {
            start: visStartRow * this.colCount + colStart,
            end: Math.min(this.totalCount, visEndRow * this.colCount),
            overscanStart: startRow * this.colCount + colStart,
            overscanEnd: Math.min(this.totalCount, endRow * this.colCount),
            total: this.totalCount,
          }
        : {
            start: visStartRow,
            end: visEndRow,
            overscanStart: startRow,
            overscanEnd: endRow,
            total: this.totalCount,
          };
      const ev = new CustomEvent<VirtualRangeDetail>('virtual-range', {
        detail,
        bubbles: true,
        composed: true,
      });
      if (this.plan.rh) {
        const [fnName, specs] = this.plan.rh;
        const fn = (this.host as unknown as Record<string, unknown>)[fnName];
        if (typeof fn === 'function') {
          const args = specs.map((a) => (
            a[0] === 'e' ? ev
              : a[0] === 'p' ? readHostPath(this.host, String(a[1]))
              : a[0] === 'b' ? a[1] === 1
              : a[0] === 'z' ? null
              : a[1]
          ));
          fn.apply(this.host, args);
        }
      }
      this.container.dispatchEvent(ev);
    }
  }

  scrollToIndex(index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    if (this.disposed || this.totalCount <= 0) return Promise.resolve(false);
    const clamped = Math.max(0, Math.min(Math.floor(index), this.totalCount - 1));
    const rowIdx = this.plan.m === MODE_GRID ? Math.floor(clamped / this.colCount) : clamped;
    const rowTop = this.logicalOffsetOf(rowIdx);
    const rowH = this.bit ? this.bit.size(rowIdx) : this.rowPitchPx;
    const { scrollTop, viewportH } = this.getViewportMetrics();
    const align = options?.align ?? 'nearest';
    let target = rowTop;
    if (align === 'center') target = rowTop - (viewportH - rowH) / 2;
    else if (align === 'end') target = rowTop - viewportH + rowH;
    else if (align === 'nearest') {
      if (rowTop >= scrollTop && rowTop + rowH <= scrollTop + viewportH) target = scrollTop;
      else if (rowTop > scrollTop) target = rowTop - viewportH + rowH;
    }
    const totalLogical = this.totalLogicalPx();
    if (totalLogical > SAFE_NATIVE_EXTENT_PX) {
      const maxPhys = Math.max(1, SAFE_NATIVE_EXTENT_PX - viewportH);
      const maxLog = Math.max(1, totalLogical - viewportH);
      target = (Math.max(0, target) / maxLog) * maxPhys;
    }
    this.setScrollTop(target);
    this.renderWindow(false);
    if (options?.focus) {
      const hit = this.rows.find((r) => r.index === clamped);
      if (hit?.el && 'focus' in hit.el) (hit.el as HTMLElement).focus();
    }
    return Promise.resolve(true);
  }

  scrollToKey(key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    const items = this.items;
    for (let i = 0; i < items.length; i++) {
      const logicalIdx = this.windowStart + i;
      if (entryKey(this.rep, items[i], logicalIdx) === key) {
        return this.scrollToIndex(logicalIdx, options);
      }
    }
    return Promise.resolve(false);
  }

  dispose(remove: boolean | 2): void {
    if (this.disposed) return;
    this.disposed = true;
    if (this.rafId) {
      this.container.ownerDocument.defaultView?.cancelAnimationFrame(this.rafId);
      this.rafId = 0;
    }
    this.ro?.disconnect();
    this.scrollRoot.removeEventListener('scroll', this.onScroll);
    if (this.scrollRoot === this.container.ownerDocument.defaultView) {
      this.scrollRoot.removeEventListener('resize', this.onScroll);
    }
    if (this.stickyRow) {
      const entry = this.stickyRow.entry;
      if (this.rep.f === 1) disposeView(this.host, entry as AotView, remove);
      else if (remove === true) removeEntry(this.host, this.rep, entry);
      this.stickyRow = null;
    }
    if (this.rep.f === 1) this.rep.vst = undefined;
    for (let i = 0; i < this.rows.length; i++) {
      const entry = this.rows[i].entry;
      if (this.rep.f === 1) disposeView(this.host, entry as AotView, remove);
      else if (remove === true) removeEntry(this.host, this.rep, entry);
    }
    this.rows.length = 0;
    if (remove === true) {
      this.topSpacer.remove();
      this.bottomSpacer.remove();
      this.gapSpacer?.remove();
    }
    this.gapSpacer = null;
    const set = hostStates.get(this.host);
    set?.delete(this);
    let keepMask = 0;
    set?.forEach((o) => {
      if (!o.disposed) keepMask |= +(o.container === this.container) | (+(o.tableEl === this.tableEl) << 1);
    });
    if (!(keepMask & 1)) this.container.removeAttribute('data-wv-list');
    if (this.tableEl && !(keepMask & 2)) this.tableEl.removeAttribute('data-wv-table');
    if (set && !set.size) hostStates.delete(this.host);
  }
}

// ── SSR Seed Adoption & Engine Registration ─────────────────────────

function consumeSeedById(seedId: number): VirtualSeedV1 | undefined {
  if (!Number.isFinite(seedId) || typeof window === 'undefined') return undefined;
  const w = window.__webui as (Record<string, unknown> & { virtualSeeds?: VirtualSeedV1[] }) | undefined;
  const seeds = w?.virtualSeeds;
  const idx = Array.isArray(seeds) ? seeds.findIndex((s) => s?.id === seedId) : -1;
  if (idx < 0) return undefined;
  const seed = seeds!.splice(idx, 1)[0];
  if (!seeds!.length) delete w!.virtualSeeds;
  return seed;
}

function parseSeed(el: Element): VirtualSeedV1 | undefined {
  const raw = el.getAttribute('data-wv-seed');
  if (!raw) return undefined;
  el.removeAttribute('data-wv-seed');
  return consumeSeedById(Number(raw));
}

function snapshotSeeds(root: ParentNode | null | undefined, doc?: Document | null): void {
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

interface SsrVirtualLayout {
  top?: HTMLElement;
  bottom?: HTMLElement;
  gap?: HTMLElement;
  stickyStart: Comment | null;
  stickyEnd: Comment | null;
  seed?: VirtualSeedV1;
}

function scanSsrVirtualRange(start: Comment, end: Comment | null): SsrVirtualLayout {
  const out: SsrVirtualLayout = { stickyStart: null, stickyEnd: null };
  for (let cur: Node | null = start.nextSibling; cur && cur !== end; cur = cur.nextSibling) {
    if (cur.nodeType === 1) {
      const el = cur as HTMLElement;
      const seed = savedSeeds.get(el) ?? parseSeed(el);
      if (seed) {
        savedSeeds.delete(el);
        out.seed ??= seed;
      }
      const sp = el.getAttribute('data-wv-spacer');
      if (sp?.endsWith('start')) out.top = el;
      else if (sp?.endsWith('end')) out.bottom = el;
      else if (sp === 'gap') out.gap = el;
    } else if (cur.nodeType === 8) {
      const d = (cur as Comment).data;
      if (d === 'wvs') out.stickyStart = cur as Comment;
      else if (d === '/wvs') out.stickyEnd = cur as Comment;
    }
  }
  return out;
}

setAotVirtualEngine({
  hydrate(
    host: AotHost,
    rep: AotRepeat,
    marker: SSRRepeatRange | undefined,
    items: readonly unknown[],
    hasCol: boolean,
    stale: Node[],
  ): boolean {
    const plan = rep.vp;
    const container = rep.c;
    if (!plan || !container || container.nodeType !== 1) return false;
    const elContainer = container as Element;
    snapshotSeeds(elContainer.getRootNode() as ParentNode, elContainer.ownerDocument);
    const ssr = marker?.start
      ? scanSsrVirtualRange(marker.start, marker.end ?? null)
      : { stickyStart: null, stickyEnd: null };
    const state = new AotVirtualState(host, rep, plan, elContainer, ssr.top, ssr.bottom);
    if (ssr.gap) state.gapSpacer = ssr.gap;
    if (ssr.seed) {
      setSpacerPx(state.topSpacer, plan.ck, ssr.seed.topPx);
      setSpacerPx(state.bottomSpacer, plan.ck, ssr.seed.bottomPx);
    }
    rep.vh = state;
    rep.y = hasCol;
    const endMarker = marker?.end ?? null;
    if (endMarker) stale.push(endMarker);

    const hydrateRow = (logicalIdx: number, start: Comment, end: Node | null): ActiveRow | null => {
      const known = hasCol && logicalIdx < items.length;
      const item = known ? items[logicalIdx] : undefined;
      if (rep.f === 0) {
        const row = rep.b.y(start, item, known);
        return row ? { index: logicalIdx, key: entryKey(rep, item, logicalIdx), entry: row, el: row.n } : null;
      }
      const childScope = { n: rep.iv, v: item, p: rep.s, b: rep.b, k: known, pr: host.$i(rep.col, rep.s) };
      const child = rep.b.y(host, elContainer, childScope, start, end);
      child.p = rep.o;
      registerHydratedRange(child, start, end);
      return { index: logicalIdx, key: entryKey(rep, item, logicalIdx), entry: child, el: entryFirstElement(rep, child) };
    };

    if (ssr.stickyStart && ssr.stickyEnd && ssr.seed?.stickyIndex !== undefined) {
      state.stickyRow = hydrateRow(ssr.seed.stickyIndex, ssr.stickyStart, ssr.stickyEnd);
      stale.push(ssr.stickyStart, ssr.stickyEnd);
    }

    const itemMarkers = marker?.items ?? [];
    const seedStart = ssr.seed?.start ?? 0;
    for (let j = 0; j < itemMarkers.length; j++) {
      const row = hydrateRow(seedStart + j, itemMarkers[j], itemMarkers[j + 1] ?? ssr.bottom ?? endMarker);
      if (row) state.rows.push(row);
      stale.push(itemMarkers[j]);
    }
    if (rep.f === 1) rep.vst = state.stickyRow ? (state.stickyRow.entry as AotView) : undefined;
    const rs = rep.rs as (AotLeafRow | AotView)[];
    rs.length = state.rows.length;
    for (let i = 0; i < state.rows.length; i++) rs[i] = state.rows[i].entry;
    afterHydrateRoot(() => {
      if (state.disposed) return;
      if (state.stickyRow && !state.stickyRow.el) {
        state.stickyRow.el = entryFirstElement(rep, state.stickyRow.entry);
      }
      for (let i = 0; i < state.rows.length; i++) {
        if (!state.rows[i].el) state.rows[i].el = entryFirstElement(rep, state.rows[i].entry);
      }
      if (hasCol) state.sync(items, false);
    });
    return true;
  },

  sync(host: AotHost, rep: AotRepeat, items: readonly unknown[], full?: boolean): void {
    const plan = rep.vp;
    const container = rep.c;
    if (!plan || !container || container.nodeType !== 1) return;
    let state = rep.vh as AotVirtualState | undefined;
    if (!state) {
      state = new AotVirtualState(host, rep, plan, container as Element);
      rep.vh = state;
    }
    state.sync(items, full);
  },

  dispose(_host: AotHost, rep: AotRepeat, remove: boolean | 2): void {
    (rep.vh as AotVirtualState | undefined)?.dispose(remove);
  },

  scrollToIndex(host: AotHost, index: number, options?: VirtualScrollToOptions): Promise<boolean> {
    const state = selectHostState(host, options?.target);
    return state ? state.scrollToIndex(index, options) : Promise.resolve(false);
  },

  scrollToKey(host: AotHost, key: string | number, options?: VirtualScrollToOptions): Promise<boolean> {
    const state = selectHostState(host, options?.target);
    return state ? state.scrollToKey(key, options) : Promise.resolve(false);
  },
});

function selectHostState(host: AotHost, target?: number | Element): AotVirtualState | undefined {
  const set = hostStates.get(host);
  if (!set || !set.size) return undefined;
  if (typeof target === 'number') {
    for (const s of set) if (s.plan.r === target) return s;
    return undefined;
  }
  if (target) {
    for (const s of set) if (s.container === target || s.scrollRoot === target) return s;
    return undefined;
  }
  return set.values().next().value;
}
