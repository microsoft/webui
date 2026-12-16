// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in 2D uniform grid engine (`@microsoft/webui-framework/virtual/grid.js`).
 *
 * Performs 2D row + column windowing with full-span block spacers and a single
 * container `padding-inline-start` / `padding-inline-end` offset (zero per-row
 * horizontal spacer nodes). Supports both flat CSS Grid galleries and ARIA
 * `role="grid"` / `role="treegrid"` row-grouped tables with UIA/Narrator-valid
 * `aria-rowcount` / `aria-colcount` / `aria-rowindex` / `aria-colindex`.
 */

import type { RepeatBinding, RepeatKey, ScopeFrame } from '../element/types.js';
import type { PathSpec, TemplateBlockMeta, VirtualPlanV1, VirtualSeedV1 } from '../template-types.js';
import {
  createSpacerElement,
  extractItemKey,
  firstRowElement,
  moveInstanceAfter,
  moveNodeBefore,
  registerGridStrategy,
  resolveInstanceAriaPosMask,
  setSpacerHeight,
} from './fixed.js';
import {
  DEFAULT_REST_OVERSCAN,
  FLAG_IS_ARIA_GRID,
  type GridHostState,
  type GridStrategy,
  type GridViewportResult,
  type RenderedRow,
  type VirtualHostElement,
} from './types.js';

const CONTAINER_PROPS = [
  'paddingInlineStart',
  'paddingInlineEnd',
  'display',
  'gridTemplateColumns',
  'gridTemplateRows',
] as const;

interface ContainerSnapshot {
  s: string[];
  ar?: boolean;
  ac?: boolean;
}

const savedContainers = new WeakMap<HTMLElement, ContainerSnapshot>();

function snapshotContainer(el: HTMLElement): ContainerSnapshot {
  let snap = savedContainers.get(el);
  if (!snap) {
    snap = { s: CONTAINER_PROPS.map((p) => el.style[p]) };
    savedContainers.set(el, snap);
  }
  return snap;
}

function setStyle(el: HTMLElement, prop: 'inlineSize' | 'blockSize' | 'paddingInlineStart' | 'paddingInlineEnd' | 'marginInlineStart' | 'display' | 'gridTemplateColumns' | 'gridTemplateRows' | 'gridRowStart' | 'gridColumnStart', val: string): void {
  if (el.style[prop] !== val) el.style[prop] = val;
}

function setAttr(el: Element, name: string, val: string): void {
  if (el.getAttribute(name) !== val) el.setAttribute(name, val);
}

function computeGridWindow(
  s: GridHostState,
  totalCols: number,
  scrollTop: number,
  scrollLeft: number,
  rowOverscanBefore: number,
  rowOverscanAfter: number,
): GridViewportResult {
  const { p: plan, rs, cs, tt: totalItems, vh: viewportHeight, vw: viewportWidth, rt: isRtl } = s;
  const safeCols = Math.max(1, totalCols);
  const totalRows = Math.ceil(totalItems / safeCols);
  let rowStart = 0;
  let rowEnd = 0;
  if (totalRows > 0) {
    rowStart = Math.max(0, Math.floor(scrollTop / rs) - rowOverscanBefore);
    rowEnd = Math.min(totalRows, Math.ceil((scrollTop + viewportHeight) / rs) + rowOverscanAfter);
  }
  const inline = isRtl ? Math.abs(scrollLeft) : Math.max(0, scrollLeft);
  const co = plan.ov !== undefined ? Math.min(8, plan.ov) : DEFAULT_REST_OVERSCAN;
  const colStart = Math.max(0, Math.floor(inline / cs) - co);
  const colEnd = Math.min(safeCols, Math.ceil((inline + viewportWidth) / cs) + co);
  return {
    rowStart, rowEnd, colStart, colEnd, totalRows, totalCols: safeCols,
    topPx: rowStart * rs, bottomPx: Math.max(0, (totalRows - rowEnd) * rs),
    inlineStartPx: colStart * cs, inlineEndPx: Math.max(0, (safeCols - colEnd) * cs),
  };
}

function applyContainerGridStyles(
  container: HTMLElement,
  startSpacer: Element,
  plan: VirtualPlanV1,
  cs: number,
  win: GridViewportResult,
  selfScroll: boolean,
  acMask: number,
  hasLead: boolean,
  hasTrail: boolean,
): void {
  const snap = snapshotContainer(container);
  const cols = Math.max(1, win.colEnd - win.colStart);
  const sp = startSpacer as HTMLElement;
  if (selfScroll) {
    setStyle(container, 'paddingInlineStart', '');
    setStyle(container, 'paddingInlineEnd', '');
    setStyle(sp, 'inlineSize', `${win.totalCols * cs}px`);
  } else {
    setStyle(container, 'paddingInlineStart', `${win.inlineStartPx}px`);
    setStyle(container, 'paddingInlineEnd', `${win.inlineEndPx}px`);
    setStyle(sp, 'inlineSize', `${Math.max(0, win.totalCols * cs - win.inlineStartPx)}px`);
  }
  if ((plan.fl & FLAG_IS_ARIA_GRID) !== 0) {
    if ((acMask & 1) === 0) { snap.ar = true; setAttr(container, 'aria-rowcount', String(win.totalRows)); }
    if ((acMask & 2) === 0) { snap.ac = true; setAttr(container, 'aria-colcount', String(win.totalCols)); }
  } else {
    setStyle(container, 'display', 'grid');
    let tpl = `repeat(${cols}, ${cs}px)`;
    if (selfScroll && (win.inlineStartPx > 0 || hasLead)) tpl = `${win.inlineStartPx}px ${tpl}`;
    if (selfScroll && (win.inlineEndPx > 0 || hasTrail)) tpl = `${tpl} ${win.inlineEndPx}px`;
    setStyle(container, 'gridTemplateColumns', tpl);
  }
}

function styleAriaRow(
  rowEl: HTMLElement,
  r: number,
  colStart: number,
  colEnd: number,
  cs: number,
  rs: number,
  selfScroll: boolean,
  winInlineStartPx: number,
  offCols: readonly number[],
): number {
  setAttr(rowEl, 'aria-rowindex', String(r + 1));
  setStyle(rowEl, 'display', 'grid');
  setStyle(rowEl, 'blockSize', `${rs}px`);
  let minCol = colStart;
  let maxCol = colEnd - 1;
  for (let i = 0; i < offCols.length; i++) {
    if (offCols[i] < minCol) minCol = offCols[i];
    if (offCols[i] > maxCol) maxCol = offCols[i];
  }
  const span = Math.max(1, maxCol - minCol + 1);
  setStyle(rowEl, 'gridTemplateColumns', `repeat(${span}, ${cs}px)`);
  setStyle(rowEl, 'inlineSize', `${span * cs}px`);
  const misPx = offCols.length > 0
    ? (selfScroll ? minCol * cs : (minCol - colStart) * cs)
    : (selfScroll ? winInlineStartPx : 0);
  setStyle(rowEl, 'marginInlineStart', `${misPx}px`);
  return minCol;
}

function hydrateCell(
  host: VirtualHostElement,
  binding: RepeatBinding,
  blockMeta: TemplateBlockMeta,
  parent: HTMLElement,
  marker: Comment,
  boundary: Node | null,
  globalIdx: number,
  colIdx: number,
  itemVal: unknown,
  keyPath: PathSpec | undefined,
  isAriaGrid: boolean,
  amMask: number,
): RenderedRow {
  const inst = host.$hydrate(parent, blockMeta, {
    name: binding.itemVar, value: itemVal, parent: binding.scope, known: itemVal !== undefined,
  }, marker, boundary);
  inst.parent = binding.owner;
  const el = firstRowElement(inst);
  if (isAriaGrid && el && (resolveInstanceAriaPosMask(host, inst, amMask, binding.owner.fragment) & 4) === 0) {
    setAttr(el, 'aria-colindex', String(colIdx + 1));
  }
  return { index: globalIdx, key: extractItemKey(itemVal, keyPath, globalIdx), instance: inst, element: el };
}

const gridStrategyImpl: GridStrategy = {
  computeWindow: computeGridWindow,

  adoptSSR(s, seed, anchor, endMarker, blockMeta, staleMarkers) {
    const { h: host, b: binding, p: plan, rs, cs, el: container, it: items, am: amMask, ac: acMask } = s;
    const doc = host.ownerDocument;
    const isAria = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;
    const totalCols = Math.max(1, seed?.grid ? seed.grid[2] : (typeof plan.cp === 'number' ? plan.cp : 1));
    const colStart = seed?.grid ? seed.grid[0] : 0;
    const colCount = seed?.grid ? seed.grid[1] : totalCols;
    const colEnd = colStart + colCount;
    const totalItems = seed?.total ?? items.length;
    const startIdx = seed?.start ?? 0;
    const rowStart = Math.floor(startIdx / totalCols);
    const isSparse = plan.ct !== undefined;
    const avail = isSparse ? Math.min(items.length, Math.max(0, totalItems - startIdx)) : Math.max(0, totalItems - startIdx);
    const sliceEnd = startIdx + avail;
    const keyPath = binding.keyState?.path;

    let fStart: Element | null = null;
    let fEnd: Element | null = null;
    const cells = new Map<number, RenderedRow>();
    const rowWrappers = new Map<number, HTMLElement>();
    const flatMarkers: Comment[] = [];

    for (let cur = anchor.nextSibling; cur && cur !== endMarker; cur = cur.nextSibling) {
      if (cur.nodeType === 1) {
        const el = cur as HTMLElement;
        const sp = el.getAttribute('data-wv-spacer');
        if (sp === 'grid-start' || sp === 'start') fStart = el;
        else if (sp === 'grid-end' || sp === 'end') fEnd = el;
        else if (isAria) {
          const rv = el.getAttribute('data-wv-row');
          if (rv !== null) {
            const r = Number(rv);
            rowWrappers.set(r, el);
            const rm: Comment[] = [];
            for (let ch = el.firstChild; ch; ch = ch.nextSibling) {
              if (ch.nodeType === 8 && (ch as Comment).data === 'wi') rm.push(ch as Comment);
            }
            const c0 = Math.max(r * totalCols + colStart, startIdx);
            for (let k = 0; k < rm.length; k++) {
              const g = c0 + k;
              const l = isSparse ? g - startIdx : g;
              cells.set(g, hydrateCell(host, binding, blockMeta, el, rm[k], k + 1 < rm.length ? rm[k + 1] : null, g, g - r * totalCols, l >= 0 && l < items.length ? items[l] : undefined, keyPath, true, amMask));
              staleMarkers.push(rm[k]);
            }
            styleAriaRow(el, r, colStart, colEnd, cs, rs, plan.sr === 0, colStart * cs, []);
          }
        }
      } else if (!isAria && cur.nodeType === 8 && (cur as Comment).data === 'wi') {
        flatMarkers.push(cur as Comment);
      }
    }

    if (!isAria && flatMarkers.length > 0) {
      let m = 0;
      const totalRows = Math.ceil(totalItems / totalCols);
      for (let r = rowStart; r < totalRows && m < flatMarkers.length; r++) {
        const c0 = Math.max(r * totalCols + colStart, startIdx);
        const c1 = Math.min(r * totalCols + colEnd, sliceEnd);
        for (let g = c0; g < c1 && m < flatMarkers.length; g++, m++) {
          const l = isSparse ? g - startIdx : g;
          cells.set(g, hydrateCell(host, binding, blockMeta, container, flatMarkers[m], m + 1 < flatMarkers.length ? flatMarkers[m + 1] : (fEnd ?? endMarker), g, g - r * totalCols, l >= 0 && l < items.length ? items[l] : undefined, keyPath, false, amMask));
          staleMarkers.push(flatMarkers[m]);
        }
      }
    }

    const ss = fStart ?? createSpacerElement(doc, plan, 'grid-start');
    const es = fEnd ?? createSpacerElement(doc, plan, 'grid-end');
    if (!fStart) moveNodeBefore(container, ss, anchor.nextSibling);
    if (!fEnd) moveNodeBefore(container, es, endMarker && endMarker.parentNode === container ? endMarker : null);

    const totalRows = Math.ceil(totalItems / totalCols);
    const rRows = isAria ? rowWrappers.size : (avail > 0 ? Math.min(totalRows - rowStart, Math.ceil((sliceEnd - rowStart * totalCols) / totalCols)) : 0);
    const win: GridViewportResult = {
      rowStart, rowEnd: Math.min(totalRows, rowStart + rRows), colStart, colEnd: Math.min(totalCols, colEnd),
      totalRows, totalCols,
      topPx: rowStart * rs,
      bottomPx: Math.max(0, (totalRows - rowStart - rRows) * rs),
      inlineStartPx: colStart * cs,
      inlineEndPx: Math.max(0, (totalCols - colEnd) * cs),
    };
    applyContainerGridStyles(container, ss, plan, cs, win, plan.sr === 0, acMask, false, false);
    return [ss, es, cells, rowWrappers, win];
  },

  reconcile(s, totalCols, win, dataChanged) {
    const {
      h: host, b: binding, p: plan, rs, cs, el: container, ss: startSpacer, es: endSpacer, gs: gapSpacers,
      it: items, ds: dataStart, tt: totalItems, rm: cells, gw: rowWrappers, le: leasedKeys, am: amMask, ac: acMask,
    } = s;
    const isSparse = plan.ct !== undefined;
    const isAria = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;
    const keyPath = binding.keyState?.path;
    const selfScroll = plan.sr === 0;

    let byKey: Map<RepeatKey, RenderedRow> | null = null;
    if (dataChanged && cells.size > 0) {
      byKey = new Map<RepeatKey, RenderedRow>();
      for (const row of cells.values()) byKey.set(row.key, row);
    }
    const next = byKey ? new Map<number, RenderedRow>() : cells;

    const desired = new Set<number>();
    for (let r = win.rowStart; r < win.rowEnd; r++) {
      for (let c = win.colStart; c < win.colEnd; c++) {
        const idx = r * totalCols + c;
        if (idx >= totalItems) break;
        const l = isSparse ? idx - dataStart : idx;
        if (l >= 0 && l < items.length) desired.add(idx);
      }
    }

    if (!byKey) {
      for (const [idx, row] of cells) {
        if (!desired.has(idx) && !leasedKeys.has(row.key)) { host.$removeInstance(row.instance); cells.delete(idx); }
      }
    }

    const ensureCell = (g: number, c: number, parent: HTMLElement): RenderedRow | null => {
      const l = isSparse ? g - dataStart : g;
      if (l < 0 || l >= items.length) return null;
      const val = items[l];
      const key = extractItemKey(val, keyPath, g);
      let row = byKey ? byKey.get(key) : cells.get(g);
      if (row) {
        if (byKey) {
          byKey.delete(key);
          row.index = g;
          const scope = row.instance.scope;
          const skip = dataChanged !== 2 && row.instance.meta.fs === 3 && scope?.known && !scope.u && Object.is(scope.value, val);
          if (scope) { scope.value = val; scope.known = true; if (!skip) scope.u = 2; }
          if (!skip) {
            host.$updateInstance(row.instance);
            if (scope) scope.u = 0;
          }
          if (amMask < 0) row.element = firstRowElement(row.instance);
          next.set(g, row);
        }
        if (isAria && row.element && (resolveInstanceAriaPosMask(host, row.instance, amMask, binding.owner.fragment) & 4) === 0) {
          setAttr(row.element, 'aria-colindex', String(c + 1));
        }
        return row;
      }
      const inst = host.$createBlockInstance(binding.blockIndex, { name: binding.itemVar, value: val, parent: binding.scope, known: true }, binding.owner, parent);
      if (!inst) return null;
      const el = firstRowElement(inst);
      if (isAria && el && (resolveInstanceAriaPosMask(host, inst, amMask, binding.owner.fragment) & 4) === 0) {
        setAttr(el, 'aria-colindex', String(c + 1));
      }
      row = { index: g, key, instance: inst, element: el };
      next.set(g, row);
      return row;
    };

    const leasedCells = new Map<number, RenderedRow>();
    if (byKey) {
      for (const [k, row] of byKey) {
        if (!leasedKeys.has(k)) continue;
        let ng = -1;
        for (let i = 0; i < items.length; i++) {
          const g = isSparse ? dataStart + i : i;
          if (g >= totalItems) break;
          if (extractItemKey(items[i], keyPath, g) === k) {
            ng = g;
            const scope = row.instance.scope;
            const skip = dataChanged !== 2 && row.instance.meta.fs === 3 && scope?.known && !scope.u && Object.is(scope.value, items[i]);
            if (scope) { scope.value = items[i]; scope.known = true; if (!skip) scope.u = 2; }
            if (!skip) {
              host.$updateInstance(row.instance);
              if (scope) scope.u = 0;
            }
            break;
          }
        }
        if (ng >= 0) {
          row.index = ng;
          if (!desired.has(ng)) { byKey.delete(k); next.set(ng, row); leasedCells.set(ng, row); }
        } else if (isSparse && row.index < totalItems) {
          byKey.delete(k); next.set(row.index, row); leasedCells.set(row.index, row);
        }
      }
    } else {
      for (const [idx, row] of cells) if (!desired.has(idx) && leasedKeys.has(row.key)) leasedCells.set(idx, row);
    }

    const aboveSet = new Set<number>();
    const belowSet = new Set<number>();
    const leasedCols = new Map<number, number[]>();
    let hasLead = false;
    let hasTrail = false;
    for (const idx of leasedCells.keys()) {
      const r = Math.floor(idx / totalCols);
      const c = idx % totalCols;
      if (r < win.rowStart) aboveSet.add(r);
      else if (r >= win.rowEnd) belowSet.add(r);
      if (c < win.colStart) hasLead = true;
      else if (c >= win.colEnd) hasTrail = true;
      let arr = leasedCols.get(r);
      if (!arr) { arr = []; leasedCols.set(r, arr); }
      arr.push(c);
    }
    for (const arr of leasedCols.values()) if (arr.length > 1) arr.sort((a, b) => a - b);

    const above = Array.from(aboveSet).sort((a, b) => a - b);
    const below = Array.from(belowSet).sort((a, b) => a - b);
    const firstRow = above.length > 0 ? above[0] : win.rowStart;
    const lastRowEnd = below.length > 0 ? below[below.length - 1] + 1 : win.rowEnd;

    applyContainerGridStyles(container, startSpacer, plan, cs, win, selfScroll, acMask, hasLead, hasTrail);

    let cursor: Node | null = binding.start;
    moveNodeBefore(container, startSpacer, cursor ? cursor.nextSibling : container.firstChild);
    cursor = startSpacer;

    let gu = 0;
    const allocGap = (px: number): HTMLElement => {
      let sp = gapSpacers[gu];
      if (!sp) { sp = createSpacerElement(host.ownerDocument, plan, 'grid-gap'); gapSpacers.push(sp); }
      gu++;
      setSpacerHeight(sp, plan, px);
      return sp as HTMLElement;
    };

    // Positive numbers are row indices; negative numbers are `-gapRows`.
    const bands: number[] = [];
    for (let i = 0; i < above.length; i++) {
      bands.push(above[i]);
      const nxt = i + 1 < above.length ? above[i + 1] : win.rowStart;
      if (nxt > above[i] + 1) bands.push(-(nxt - (above[i] + 1)));
    }
    for (let r = win.rowStart; r < win.rowEnd; r++) bands.push(r);
    let prevEnd = win.rowEnd;
    for (let i = 0; i < below.length; i++) {
      if (below[i] > prevEnd) bands.push(-(below[i] - prevEnd));
      bands.push(below[i]);
      prevEnd = below[i] + 1;
    }

    const visitRowCells = (r: number, off: readonly number[], parent: HTMLElement, onCell: (c: number, cell: RenderedRow) => void) => {
      for (let i = 0; i < off.length && off[i] < win.colStart; i++) {
        const cell = leasedCells.get(r * totalCols + off[i]);
        if (cell) onCell(off[i], cell);
      }
      if (r >= win.rowStart && r < win.rowEnd) {
        for (let c = win.colStart; c < win.colEnd; c++) {
          const idx = r * totalCols + c;
          if (idx >= totalItems) break;
          const cell = ensureCell(idx, c, parent);
          if (cell) onCell(c, cell);
        }
      }
      for (let i = 0; i < off.length; i++) {
        if (off[i] < win.colEnd) continue;
        const cell = leasedCells.get(r * totalCols + off[i]);
        if (cell) onCell(off[i], cell);
      }
    };

    if (isAria) {
      const keep = new Set<number>(bands.filter(b => b >= 0));
      for (const [rIdx, w] of rowWrappers) if (!keep.has(rIdx)) { w.remove(); rowWrappers.delete(rIdx); }
      for (let bi = 0; bi < bands.length; bi++) {
        const b = bands[bi];
        if (b < 0) {
          const g = allocGap(-b * rs);
          moveNodeBefore(container, g, cursor ? cursor.nextSibling : null);
          cursor = g;
          continue;
        }
        const off = leasedCols.get(b) ?? [];
        let w = rowWrappers.get(b);
        if (!w) {
          w = host.ownerDocument.createElement('div');
          w.setAttribute('role', 'row');
          w.setAttribute('data-wv-row', String(b));
          rowWrappers.set(b, w);
        }
        const minCol = styleAriaRow(w, b, win.colStart, win.colEnd, cs, rs, selfScroll, win.inlineStartPx, off);
        moveNodeBefore(container, w, cursor ? cursor.nextSibling : null);
        cursor = w;
        let cc: Node | null = null;
        visitRowCells(b, off, w, (c, cell) => {
          if (cell.element) {
            if ((resolveInstanceAriaPosMask(host, cell.instance, amMask, binding.owner.fragment) & 4) === 0) {
              setAttr(cell.element, 'aria-colindex', String(c + 1));
            }
            setStyle(cell.element as HTMLElement, 'gridColumnStart', String(c - minCol + 1));
          }
          cc = moveInstanceAfter(cc, w!, cell.instance);
        });
      }
    } else {
      const tracks = new Array<string>(bands.length + 2);
      tracks[0] = 'auto';
      for (let bi = 0; bi < bands.length; bi++) tracks[bi + 1] = bands[bi] < 0 ? 'auto' : `${rs}px`;
      tracks[bands.length + 1] = 'auto';
      setStyle(container, 'gridTemplateRows', tracks.join(' '));
      setStyle(startSpacer as HTMLElement, 'gridRowStart', '1');

      const colSpan = Math.max(1, win.colEnd - win.colStart);
      const leadTrack = selfScroll && (win.inlineStartPx > 0 || hasLead);
      const baseCol = leadTrack ? 2 : 1;

      for (let bi = 0; bi < bands.length; bi++) {
        const tn = String(bi + 2);
        const b = bands[bi];
        if (b < 0) {
          const g = allocGap(-b * rs);
          setStyle(g, 'gridRowStart', tn);
          moveNodeBefore(container, g, cursor ? cursor.nextSibling : null);
          cursor = g;
          continue;
        }
        visitRowCells(b, leasedCols.get(b) ?? [], container, (c, cell) => {
          const h = cell.element as HTMLElement | null;
          if (h) {
            setStyle(h, 'gridRowStart', tn);
            if (c < win.colStart) {
              setStyle(h, 'gridColumnStart', '1');
              setStyle(h, 'marginInlineStart', `${selfScroll ? c * cs : (c - win.colStart) * cs}px`);
            } else if (c >= win.colEnd) {
              setStyle(h, 'gridColumnStart', String(baseCol + colSpan));
              const ox = (c - win.colEnd) * cs;
              setStyle(h, 'marginInlineStart', ox > 0 ? `${ox}px` : '');
            } else {
              setStyle(h, 'gridColumnStart', String(baseCol + (c - win.colStart)));
              setStyle(h, 'marginInlineStart', '');
            }
          }
          cursor = moveInstanceAfter(cursor, container, cell.instance);
        });
      }
      setStyle(endSpacer as HTMLElement, 'gridRowStart', String(bands.length + 2));
    }

    if (byKey) {
      for (const row of byKey.values()) host.$removeInstance(row.instance);
      cells.clear();
      for (const [idx, row] of next) cells.set(idx, row);
    }
    while (gapSpacers.length > gu) gapSpacers.pop()!.remove();
    moveNodeBefore(container, endSpacer, cursor ? cursor.nextSibling : null);
    return [firstRow * rs, lastRowEnd * rs];
  },

  dispose(container, rowWrappers) {
    for (const w of rowWrappers.values()) w.remove();
    rowWrappers.clear();
    const snap = savedContainers.get(container);
    if (snap) {
      savedContainers.delete(container);
      for (let i = 0; i < CONTAINER_PROPS.length; i++) container.style[CONTAINER_PROPS[i]] = snap.s[i];
      if (snap.ar) container.removeAttribute('aria-rowcount');
      if (snap.ac) container.removeAttribute('aria-colcount');
    }
  },
};

registerGridStrategy(gridStrategyImpl);
