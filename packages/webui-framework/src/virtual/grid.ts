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
import type { TemplateBlockMeta, VirtualPlanV1, VirtualSeedV1 } from '../template-types.js';
import {
  createSpacerElement,
  extractItemKey,
  firstRowElement,
  moveInstanceAfter,
  moveNodeBefore,
  registerGridStrategy,
} from './fixed.js';
import {
  DEFAULT_REST_OVERSCAN,
  FLAG_IS_ARIA_GRID,
  type GridStrategy,
  type GridViewportResult,
  type RenderedRow,
  type VirtualHostElement,
} from './types.js';

function computeGridWindow(
  plan: VirtualPlanV1,
  totalItems: number,
  totalCols: number,
  scrollTop: number,
  viewportHeight: number,
  scrollLeft: number,
  viewportWidth: number,
  isRtl: boolean,
  rowOverscanBefore: number,
  rowOverscanAfter: number,
): GridViewportResult {
  const safeCols = Math.max(1, totalCols);
  const totalRows = Math.ceil(totalItems / safeCols);
  const rowSize = plan.rs;
  const colSize = plan.cs ?? rowSize;

  let rowStart = 0;
  let rowEnd = 0;
  if (totalRows > 0) {
    const visRowStart = Math.max(0, Math.floor(scrollTop / rowSize));
    const visRowEnd = Math.min(totalRows, Math.ceil((scrollTop + viewportHeight) / rowSize));
    rowStart = Math.max(0, visRowStart - rowOverscanBefore);
    rowEnd = Math.min(totalRows, visRowEnd + rowOverscanAfter);
  }

  // Normalize horizontal logical offset for RTL scroll containers.
  const logicalScrollInline = isRtl ? Math.abs(scrollLeft) : Math.max(0, scrollLeft);
  const colOverscan = plan.ov !== undefined ? Math.min(8, plan.ov) : DEFAULT_REST_OVERSCAN;
  const visColStart = Math.max(0, Math.floor(logicalScrollInline / colSize));
  const visColEnd = Math.min(safeCols, Math.ceil((logicalScrollInline + viewportWidth) / colSize));
  const colStart = Math.max(0, visColStart - colOverscan);
  const colEnd = Math.min(safeCols, visColEnd + colOverscan);

  const topPx = rowStart * rowSize;
  const bottomPx = Math.max(0, (totalRows - rowEnd) * rowSize);
  const inlineStartPx = colStart * colSize;
  const inlineEndPx = Math.max(0, (safeCols - colEnd) * colSize);

  return {
    rowStart,
    rowEnd,
    colStart,
    colEnd,
    totalRows,
    totalCols: safeCols,
    topPx,
    bottomPx,
    inlineStartPx,
    inlineEndPx,
  };
}

function applyContainerGridStyles(
  container: HTMLElement,
  startSpacer: Element,
  plan: VirtualPlanV1,
  window: GridViewportResult,
  isSelfScrolling: boolean,
): void {
  const colSize = plan.cs ?? plan.rs;
  const colCount = Math.max(1, window.colEnd - window.colStart);
  const isAriaGrid = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;

  // Set exact scrollable inline extent on the inert block spacer so scrollWidth
  // stays `totalCols * colSize` without distorting `container.clientWidth` when
  // the grid container itself is the scrollport.
  const spacerEl = startSpacer as HTMLElement;
  if (isSelfScrolling) {
    if (container.style.paddingInlineStart) container.style.paddingInlineStart = '';
    if (container.style.paddingInlineEnd) container.style.paddingInlineEnd = '';
    const fullInline = `${window.totalCols * colSize}px`;
    if (spacerEl.style.inlineSize !== fullInline) spacerEl.style.inlineSize = fullInline;
  } else {
    const padStart = `${window.inlineStartPx}px`;
    const padEnd = `${window.inlineEndPx}px`;
    if (container.style.paddingInlineStart !== padStart) container.style.paddingInlineStart = padStart;
    if (container.style.paddingInlineEnd !== padEnd) container.style.paddingInlineEnd = padEnd;
    const remInline = `${Math.max(0, window.totalCols * colSize - window.inlineStartPx)}px`;
    if (spacerEl.style.inlineSize !== remInline) spacerEl.style.inlineSize = remInline;
  }

  if (isAriaGrid) {
    if (container.getAttribute('aria-rowcount') !== String(window.totalRows)) {
      container.setAttribute('aria-rowcount', String(window.totalRows));
    }
    if (container.getAttribute('aria-colcount') !== String(window.totalCols)) {
      container.setAttribute('aria-colcount', String(window.totalCols));
    }
  } else {
    if (container.style.display !== 'grid') container.style.display = 'grid';
    const colsTemplate = isSelfScrolling && window.inlineStartPx > 0
      ? `${window.inlineStartPx}px repeat(${colCount}, ${colSize}px) ${window.inlineEndPx}px`
      : `repeat(${colCount}, ${colSize}px)`;
    if (container.style.gridTemplateColumns !== colsTemplate) {
      container.style.gridTemplateColumns = colsTemplate;
    }
  }
}

function styleAriaRowWrapper(
  rowEl: HTMLElement,
  rowIndex: number,
  colCount: number,
  colSize: number,
  rowSize: number,
  marginInlineStartPx: number,
): void {
  const rowNum = String(rowIndex + 1);
  if (rowEl.getAttribute('aria-rowindex') !== rowNum) rowEl.setAttribute('aria-rowindex', rowNum);
  if (rowEl.style.display !== 'grid') rowEl.style.display = 'grid';
  const tpl = `repeat(${Math.max(1, colCount)}, ${colSize}px)`;
  if (rowEl.style.gridTemplateColumns !== tpl) rowEl.style.gridTemplateColumns = tpl;
  const w = `${Math.max(1, colCount) * colSize}px`;
  if (rowEl.style.inlineSize !== w) rowEl.style.inlineSize = w;
  const h = `${rowSize}px`;
  if (rowEl.style.blockSize !== h) rowEl.style.blockSize = h;
  const mis = marginInlineStartPx > 0 ? `${marginInlineStartPx}px` : '0px';
  if (rowEl.style.marginInlineStart !== mis) rowEl.style.marginInlineStart = mis;
}

const gridStrategyImpl: GridStrategy = {
  computeWindow: computeGridWindow,

  adoptSSR(
    host: VirtualHostElement,
    binding: RepeatBinding,
    plan: VirtualPlanV1,
    seed: VirtualSeedV1 | undefined,
    container: HTMLElement,
    anchor: Comment,
    endMarker: Comment | null,
    blockMeta: TemplateBlockMeta,
    items: readonly unknown[],
    staleMarkers: Node[],
  ) {
    const doc = host.ownerDocument;
    const isAriaGrid = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;
    const totalCols = seed?.grid ? seed.grid[2] : (typeof plan.cp === 'number' ? plan.cp : 1);
    const colStart = seed?.grid ? seed.grid[0] : 0;
    const colCount = seed?.grid ? seed.grid[1] : totalCols;
    const totalItems = seed?.total ?? items.length;
    const startIdx = seed?.start ?? 0;
    const rowStart = Math.floor(startIdx / Math.max(1, totalCols));

    let foundStart: Element | null = null;
    let foundEnd: Element | null = null;
    const cells = new Map<number, RenderedRow>();
    const rowWrappers = new Map<number, HTMLElement>();
    const keyPath = binding.keyState?.path;

    let cursor: ChildNode | null = anchor.nextSibling;
    const flatItemMarkers: Comment[] = [];

    while (cursor && cursor !== endMarker) {
      if (cursor.nodeType === 1) {
        const el = cursor as HTMLElement;
        const sp = el.getAttribute('data-wv-spacer');
        if (sp === 'grid-start' || sp === 'start') {
          foundStart = el;
        } else if (sp === 'grid-end' || sp === 'end') {
          foundEnd = el;
        } else if (isAriaGrid && el.hasAttribute('data-wv-row')) {
          const rowIdx = Number(el.getAttribute('data-wv-row'));
          rowWrappers.set(rowIdx, el);
          const rowMarkers: Comment[] = [];
          let child = el.firstChild;
          while (child) {
            if (child.nodeType === 8 && (child as Comment).data === 'wi') {
              rowMarkers.push(child as Comment);
            }
            child = child.nextSibling;
          }
          for (let c = 0; c < rowMarkers.length; c++) {
            const globalIdx = rowIdx * totalCols + colStart + c;
            const localIdx = plan.ct ? globalIdx - startIdx : globalIdx;
            const itemVal = localIdx >= 0 && localIdx < items.length ? items[localIdx] : undefined;
            const scope: ScopeFrame = {
              name: binding.itemVar,
              value: itemVal,
              parent: binding.scope,
              known: itemVal !== undefined,
            };
            const boundary = c + 1 < rowMarkers.length ? rowMarkers[c + 1] : null;
            const inst = host.$hydrate(el, blockMeta, scope, rowMarkers[c], boundary);
            inst.parent = binding.owner;
            const cellEl = firstRowElement(inst);
            if (cellEl) cellEl.setAttribute('aria-colindex', String(colStart + c + 1));
            const key = extractItemKey(itemVal, keyPath, globalIdx);
            cells.set(globalIdx, { index: globalIdx, key, instance: inst, element: cellEl });
            staleMarkers.push(rowMarkers[c]);
          }
          styleAriaRowWrapper(el, rowIdx, colCount, plan.cs ?? plan.rs, plan.rs, plan.sr === 0 ? (seed?.grid ? seed.grid[3] : 0) : 0);
        }
      } else if (!isAriaGrid && cursor.nodeType === 8 && (cursor as Comment).data === 'wi') {
        flatItemMarkers.push(cursor as Comment);
      }
      cursor = cursor.nextSibling;
    }

    if (!isAriaGrid && flatItemMarkers.length > 0) {
      for (let i = 0; i < flatItemMarkers.length; i++) {
        const rOff = Math.floor(i / Math.max(1, colCount));
        const cOff = i % Math.max(1, colCount);
        const globalIdx = (rowStart + rOff) * totalCols + colStart + cOff;
        const localIdx = plan.ct ? globalIdx - startIdx : globalIdx;
        const itemVal = localIdx >= 0 && localIdx < items.length ? items[localIdx] : undefined;
        const scope: ScopeFrame = {
          name: binding.itemVar,
          value: itemVal,
          parent: binding.scope,
          known: itemVal !== undefined,
        };
        const boundary: Node | null = i + 1 < flatItemMarkers.length
          ? flatItemMarkers[i + 1]
          : (foundEnd ?? endMarker);
        const inst = host.$hydrate(container, blockMeta, scope, flatItemMarkers[i], boundary);
        inst.parent = binding.owner;
        const cellEl = firstRowElement(inst);
        const key = extractItemKey(itemVal, keyPath, globalIdx);
        cells.set(globalIdx, { index: globalIdx, key, instance: inst, element: cellEl });
        staleMarkers.push(flatItemMarkers[i]);
      }
    }

    const startSpacer = foundStart ?? createSpacerElement(doc, plan, 'grid-start');
    const endSpacer = foundEnd ?? createSpacerElement(doc, plan, 'grid-end');
    if (!foundStart) moveNodeBefore(container, startSpacer, anchor.nextSibling);
    if (!foundEnd) moveNodeBefore(container, endSpacer, endMarker && endMarker.parentNode === container ? endMarker : null);

    const totalRows = Math.ceil(totalItems / Math.max(1, totalCols));
    const renderedRows = colCount > 0 ? Math.ceil(cells.size / colCount) : 0;
    const win: GridViewportResult = {
      rowStart,
      rowEnd: Math.min(totalRows, rowStart + renderedRows),
      colStart,
      colEnd: Math.min(totalCols, colStart + colCount),
      totalRows,
      totalCols,
      topPx: seed?.topPx ?? rowStart * plan.rs,
      bottomPx: seed?.bottomPx ?? Math.max(0, (totalRows - rowStart - renderedRows) * plan.rs),
      inlineStartPx: seed?.grid ? seed.grid[3] : colStart * (plan.cs ?? plan.rs),
      inlineEndPx: seed?.grid ? seed.grid[4] : Math.max(0, (totalCols - colStart - colCount) * (plan.cs ?? plan.rs)),
    };
    applyContainerGridStyles(container, startSpacer, plan, win, plan.sr === 0);
    return { startSpacer, endSpacer, cells, rowWrappers, window: win };
  },

  reconcile(
    host: VirtualHostElement,
    binding: RepeatBinding,
    plan: VirtualPlanV1,
    container: HTMLElement,
    startSpacer: Element,
    endSpacer: Element,
    items: readonly unknown[],
    dataStart: number,
    totalItems: number,
    totalCols: number,
    win: GridViewportResult,
    cells: Map<number, RenderedRow>,
    rowWrappers: Map<number, HTMLElement>,
    leasedKeys: ReadonlySet<RepeatKey>,
  ): void {
    const isSparse = plan.ct !== undefined;
    const isAriaGrid = (plan.fl & FLAG_IS_ARIA_GRID) !== 0;
    const colSize = plan.cs ?? plan.rs;
    const keyPath = binding.keyState?.path;

    const isSelfScrolling = plan.sr === 0;
    applyContainerGridStyles(container, startSpacer, plan, win, isSelfScrolling);

    // Determine exact desired set of global cell indices in strictly ascending row-major order.
    const desired = new Set<number>();
    const activeRows: number[] = [];
    for (let r = win.rowStart; r < win.rowEnd; r++) {
      let rowHasCell = false;
      for (let c = win.colStart; c < win.colEnd; c++) {
        const idx = r * totalCols + c;
        if (idx >= totalItems) break;
        const localIdx = isSparse ? idx - dataStart : idx;
        if (localIdx < 0 || localIdx >= items.length) continue;
        desired.add(idx);
        rowHasCell = true;
      }
      if (rowHasCell) activeRows.push(r);
    }

    // Remove departed non-leased cells.
    for (const [idx, row] of cells) {
      if (!desired.has(idx) && !leasedKeys.has(row.key)) {
        host.$removeInstance(row.instance);
        cells.delete(idx);
      }
    }

    // Helper to get or create a cell instance inside `parentNode`.
    const ensureCell = (globalIdx: number, colIdx: number, parentNode: HTMLElement): RenderedRow | null => {
      const localIdx = isSparse ? globalIdx - dataStart : globalIdx;
      if (localIdx < 0 || localIdx >= items.length) return null;
      const itemVal = items[localIdx];
      const existing = cells.get(globalIdx);
      if (existing) {
        if (existing.instance.scope) {
          existing.instance.scope.value = itemVal;
          existing.instance.scope.known = true;
        }
        host.$updateInstance(existing.instance);
        if (isAriaGrid && existing.element) {
          const colNum = String(colIdx + 1);
          if (existing.element.getAttribute('aria-colindex') !== colNum) {
            existing.element.setAttribute('aria-colindex', colNum);
          }
        }
        return existing;
      }
      const scope: ScopeFrame = {
        name: binding.itemVar,
        value: itemVal,
        parent: binding.scope,
        known: true,
      };
      const inst = host.$createBlockInstance(binding.blockIndex, scope, binding.owner, parentNode);
      if (!inst) return null;
      const el = firstRowElement(inst);
      if (isAriaGrid && el) el.setAttribute('aria-colindex', String(colIdx + 1));
      const key = extractItemKey(itemVal, keyPath, globalIdx);
      const created: RenderedRow = { index: globalIdx, key, instance: inst, element: el };
      cells.set(globalIdx, created);
      return created;
    };

    const anchor = binding.start;
    let cursor: Node | null = anchor;
    moveNodeBefore(container, startSpacer, cursor ? cursor.nextSibling : container.firstChild);
    cursor = startSpacer;

    if (isAriaGrid) {
      const activeRowSet = new Set(activeRows);
      // Retain row wrappers that still contain a leased cell.
      for (const [idx, cell] of cells) {
        if (leasedKeys.has(cell.key)) {
          activeRowSet.add(Math.floor(idx / totalCols));
        }
      }
      for (const [rIdx, wrapper] of rowWrappers) {
        if (!activeRowSet.has(rIdx)) {
          wrapper.remove();
          rowWrappers.delete(rIdx);
        }
      }
      const orderedRows = Array.from(activeRowSet).sort((a, b) => a - b);
      const colSpan = Math.max(1, win.colEnd - win.colStart);
      for (let ri = 0; ri < orderedRows.length; ri++) {
        const r = orderedRows[ri];
        let wrapper = rowWrappers.get(r);
        if (!wrapper) {
          wrapper = host.ownerDocument.createElement('div');
          wrapper.setAttribute('role', 'row');
          wrapper.setAttribute('data-wv-row', String(r));
          rowWrappers.set(r, wrapper);
        }
        styleAriaRowWrapper(wrapper, r, colSpan, colSize, plan.rs, isSelfScrolling ? win.inlineStartPx : 0);
        moveNodeBefore(container, wrapper, cursor ? cursor.nextSibling : null);
        cursor = wrapper;

        let cellCursor: Node | null = null;
        for (let c = win.colStart; c < win.colEnd; c++) {
          const idx = r * totalCols + c;
          if (idx >= totalItems) break;
          const cell = ensureCell(idx, c, wrapper);
          if (cell) cellCursor = moveInstanceAfter(cellCursor, wrapper, cell.instance);
        }
      }
    } else {
      for (let r = win.rowStart; r < win.rowEnd; r++) {
        for (let c = win.colStart; c < win.colEnd; c++) {
          const idx = r * totalCols + c;
          if (idx >= totalItems) break;
          const cell = ensureCell(idx, c, container);
          if (cell) {
            if (isSelfScrolling && cell.element) {
              const colPos = c === win.colStart && win.inlineStartPx > 0 ? '2' : '';
              const hEl = cell.element as HTMLElement;
              if (hEl.style.gridColumnStart !== colPos) hEl.style.gridColumnStart = colPos;
            }
            cursor = moveInstanceAfter(cursor, container, cell.instance);
          }
        }
      }
    }

    moveNodeBefore(container, endSpacer, cursor ? cursor.nextSibling : null);
  },

  dispose(container: HTMLElement, rowWrappers: Map<number, HTMLElement>): void {
    for (const wrapper of rowWrappers.values()) wrapper.remove();
    rowWrappers.clear();
    container.style.paddingInlineStart = '';
    container.style.paddingInlineEnd = '';
  },
};

registerGridStrategy(gridStrategyImpl);
