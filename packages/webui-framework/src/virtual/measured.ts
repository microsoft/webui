// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in measured variable-height 1D engine (`@microsoft/webui-framework/virtual/measured.js`).
 *
 * - Resident mode: exactly one `Float64Array(N + 1)` deviation Fenwick tree
 *   (zero second array, zero per-row JS objects, zero visited-key maps).
 * - Sparse mode: zero `N`-sized allocations — bounded `O(K + L)` local deviations.
 * - One shared `ResizeObserver` per `Document` (`{ box: 'border-box' }`) with
 *   batched anchor-preserving scroll correction.
 */

import type { RepeatKey } from '../element/types.js';
import type { PathSpec } from '../template-types.js';
import { extractItemKey, registerMeasuredEngine } from './fixed.js';
import type { MeasuredEngine, RenderedRow } from './types.js';

// ── Resident O(log N) single-array deviation Fenwick tree ───────────

export class DeviationFenwickTree {
  private bit: Float64Array;
  private count: number;
  private estimate: number;
  private highestBit: number;

  constructor(count: number, estimate: number) {
    this.count = Math.max(0, count);
    this.estimate = estimate;
    this.bit = new Float64Array(this.count + 1);
    this.highestBit = highestPowerOfTwo(this.count);
  }

  get length(): number {
    return this.count;
  }

  get byteLength(): number {
    return this.bit.byteLength;
  }

  /** Point-query stored deviation for 0-based `index` without a second array. */
  pointQuery(index: number): number {
    if (index < 0 || index >= this.count) return 0;
    const pos = index + 1;
    let sum = this.bit[pos];
    const stop = pos - (pos & -pos);
    for (let z = pos - 1; z !== stop; z -= z & -z) {
      sum -= this.bit[z];
    }
    return sum;
  }

  /** Sum of deviations for `[0, exclusiveEnd)`. */
  prefixSum(exclusiveEnd: number): number {
    let i = exclusiveEnd > this.count ? this.count : exclusiveEnd;
    let sum = 0;
    while (i > 0) {
      sum += this.bit[i];
      i -= i & -i;
    }
    return sum;
  }

  /** Apply `delta` to 0-based `index`. */
  add(index: number, delta: number): void {
    if (delta === 0 || index < 0 || index >= this.count) return;
    const n = this.count;
    for (let i = index + 1; i <= n; i += i & -i) {
      this.bit[i] += delta;
    }
  }

  /** Record measured height for `index`; returns change vs previous height (supports 0px collapses). */
  setHeight(index: number, height: number): number {
    if (index < 0 || index >= this.count || !Number.isFinite(height) || height < 0) return 0;
    const prevDev = this.pointQuery(index);
    const nextDev = height - this.estimate;
    const diff = nextDev - prevDev;
    if (Math.abs(diff) < 0.01) return 0;
    this.add(index, diff);
    return diff;
  }

  sizeOf(index: number): number {
    if (index < 0 || index >= this.count) return this.estimate;
    const size = this.estimate + this.pointQuery(index);
    return size > 0 ? size : 0;
  }

  offsetOf(index: number): number {
    if (index <= 0) return 0;
    const clamped = index > this.count ? this.count : index;
    return clamped * this.estimate + this.prefixSum(clamped);
  }

  totalSize(): number {
    return this.count * this.estimate + this.prefixSum(this.count);
  }

  /** Iterative Fenwick binary lifting: 0-based index containing logical offset `y`. */
  indexAtOffset(y: number): number {
    const n = this.count;
    if (n === 0 || y <= 0) return 0;
    const bit = this.bit;
    const est = this.estimate;
    let idx = 0;
    let accDev = 0;
    for (let step = this.highestBit; step > 0; step >>= 1) {
      const next = idx + step;
      if (next <= n) {
        const nextDev = accDev + bit[next];
        if (next * est + nextDev <= y) {
          idx = next;
          accDev = nextDev;
        }
      }
    }
    return idx >= n ? n - 1 : idx;
  }
}

function highestPowerOfTwo(n: number): number {
  let p = 1;
  while ((p << 1) <= n && (p << 1) > 0) p <<= 1;
  return p;
}

// ── Sparse O(K + L) bounded deviation store (zero N-sized allocations) ──

export class BoundedSparseDeviations {
  private total: number;
  private estimate: number;
  private indices: number[] = [];
  private deltas: number[] = [];
  private sumDelta = 0;

  constructor(total: number, estimate: number) {
    this.total = Math.max(0, total);
    this.estimate = estimate;
  }

  reset(total: number, estimate: number, keepIndices?: ReadonlySet<number>): void {
    this.total = Math.max(0, total);
    this.estimate = estimate;
    if (!keepIndices || keepIndices.size === 0) {
      this.indices.length = 0;
      this.deltas.length = 0;
      this.sumDelta = 0;
      return;
    }
    let write = 0;
    let sum = 0;
    for (let i = 0; i < this.indices.length; i++) {
      const idx = this.indices[i];
      if (idx < this.total && keepIndices.has(idx)) {
        this.indices[write] = idx;
        this.deltas[write] = this.deltas[i];
        sum += this.deltas[i];
        write++;
      }
    }
    this.indices.length = write;
    this.deltas.length = write;
    this.sumDelta = sum;
  }

  /**
   * Drop entries outside `keepIndices` and return the change to `offsetOf(anchorIndex)`
   * caused by removing measured rows above the viewport anchor (`-sum(removed deltas < anchorIndex)`).
   */
  prune(keepIndices: { has(index: number): boolean }, anchorIndex: number): number {
    let write = 0;
    let sum = 0;
    let deltaAboveAnchor = 0;
    for (let i = 0; i < this.indices.length; i++) {
      const idx = this.indices[i];
      const delta = this.deltas[i];
      if (idx < this.total && keepIndices.has(idx)) {
        this.indices[write] = idx;
        this.deltas[write] = delta;
        sum += delta;
        write++;
      } else if (idx < anchorIndex) {
        deltaAboveAnchor -= delta;
      }
    }
    this.indices.length = write;
    this.deltas.length = write;
    this.sumDelta = sum;
    return deltaAboveAnchor;
  }

  setHeight(index: number, height: number): number {
    if (index < 0 || index >= this.total || !Number.isFinite(height) || height < 0) return 0;
    const nextDev = height - this.estimate;
    const pos = this.lowerBound(index);
    if (pos < this.indices.length && this.indices[pos] === index) {
      const diff = nextDev - this.deltas[pos];
      if (Math.abs(diff) < 0.01) return 0;
      this.deltas[pos] = nextDev;
      this.sumDelta += diff;
      return diff;
    }
    if (Math.abs(nextDev) < 0.01) return 0;
    this.indices.splice(pos, 0, index);
    this.deltas.splice(pos, 0, nextDev);
    this.sumDelta += nextDev;
    return nextDev;
  }

  sizeOf(index: number): number {
    const pos = this.lowerBound(index);
    if (pos < this.indices.length && this.indices[pos] === index) {
      const s = this.estimate + this.deltas[pos];
      return s > 0 ? s : 0;
    }
    return this.estimate;
  }

  offsetOf(index: number): number {
    if (index <= 0) return 0;
    const clamped = index > this.total ? this.total : index;
    let dev = 0;
    for (let i = 0; i < this.indices.length && this.indices[i] < clamped; i++) {
      dev += this.deltas[i];
    }
    return clamped * this.estimate + dev;
  }

  totalSize(): number {
    return this.total * this.estimate + this.sumDelta;
  }

  indexAtOffset(y: number): number {
    if (this.total === 0 || y <= 0) return 0;
    const est = this.estimate;
    let cumDev = 0;
    let prevIdx = 0;
    for (let i = 0; i < this.indices.length; i++) {
      const devIdx = this.indices[i];
      const offsetBeforeDev = devIdx * est + cumDev;
      if (y < offsetBeforeDev) {
        const steps = Math.floor((y - (prevIdx * est + cumDev)) / est);
        return Math.min(this.total - 1, Math.max(prevIdx, prevIdx + steps));
      }
      const rowHeight = Math.max(0, est + this.deltas[i]);
      if (y < offsetBeforeDev + rowHeight) return devIdx;
      cumDev += this.deltas[i];
      prevIdx = devIdx + 1;
    }
    const baseOffset = prevIdx * est + cumDev;
    const idx = prevIdx + Math.floor(Math.max(0, y - baseOffset) / est);
    return idx >= this.total ? this.total - 1 : idx;
  }

  private lowerBound(target: number): number {
    let lo = 0;
    let hi = this.indices.length;
    while (lo < hi) {
      const mid = (lo + hi) >>> 1;
      if (this.indices[mid] < target) lo = mid + 1;
      else hi = mid;
    }
    return lo;
  }
}

// ── Single shared ResizeObserver per Document ───────────────────────

interface ObservedRowEntry {
  engine: MeasuredEngineImpl;
  index: number;
  onBatch: (deltaAboveAnchor: number) => void;
  anchorIndex: () => number;
}

class SharedDocumentRowObserver {
  private readonly observer: ResizeObserver;
  private readonly entries = new WeakMap<Element, ObservedRowEntry>();
  private readonly pendingBatches = new Map<MeasuredEngineImpl, { deltaAbove: number; onBatch: (delta: number) => void }>();

  constructor() {
    this.observer = new ResizeObserver((resizeEntries) => {
      for (let i = 0; i < resizeEntries.length; i++) {
        const entry = resizeEntries[i];
        const info = this.entries.get(entry.target);
        if (!info || !entry.target.isConnected) continue;
        const height = extractBorderBoxBlockSize(entry);
        if (height < 0 || !Number.isFinite(height)) continue;
        if (height === 0) {
          const p = entry.target.parentElement;
          if (p && p.clientWidth === 0 && p.clientHeight === 0) continue;
        }
        const diff = info.engine.recordSize(info.index, height);
        if (diff === 0) continue;
        const anchor = info.anchorIndex();
        const deltaAbove = info.index < anchor ? diff : 0;
        const existing = this.pendingBatches.get(info.engine);
        if (existing) {
          existing.deltaAbove += deltaAbove;
        } else {
          this.pendingBatches.set(info.engine, {
            deltaAbove,
            onBatch: info.onBatch,
          });
        }
      }
      if (this.pendingBatches.size > 0) {
        this.flush();
      }
    });
  }

  observe(el: Element, info: ObservedRowEntry): void {
    const prev = this.entries.get(el);
    this.entries.set(el, info);
    if (!prev) {
      this.observer.observe(el, { box: 'border-box' });
    } else if (prev.index !== info.index || prev.engine !== info.engine) {
      // A pure-flat DOM element reused for a different logical index must fire a
      // fresh observation even when the new row shares the old row's pixel height.
      this.observer.unobserve(el);
      this.observer.observe(el, { box: 'border-box' });
    }
  }

  unobserve(el: Element): void {
    if (this.entries.delete(el)) {
      this.observer.unobserve(el);
    }
  }

  private flush(): void {
    const batches = Array.from(this.pendingBatches.values());
    this.pendingBatches.clear();
    for (let i = 0; i < batches.length; i++) {
      batches[i].onBatch(batches[i].deltaAbove);
    }
  }
}

function extractBorderBoxBlockSize(entry: ResizeObserverEntry): number {
  const bbs = entry.borderBoxSize;
  if (bbs && bbs.length > 0) return bbs[0].blockSize;
  return entry.contentRect ? entry.contentRect.height : -1;
}

const docObservers = new WeakMap<Document, SharedDocumentRowObserver>();

function getDocumentObserver(doc: Document): SharedDocumentRowObserver | null {
  if (typeof ResizeObserver !== 'function') return null;
  let shared = docObservers.get(doc);
  if (!shared) {
    shared = new SharedDocumentRowObserver();
    docObservers.set(doc, shared);
  }
  return shared;
}

// ── MeasuredEngine implementation ───────────────────────────────────

class MeasuredEngineImpl implements MeasuredEngine {
  private sparse: boolean;
  private estimate: number;
  private fenwick: DeviationFenwickTree | null;
  private sparseStore: BoundedSparseDeviations | null;
  private observedDoc: Document | null = null;
  private observedElements = new Set<Element>();

  constructor(estimate: number, sparse: boolean) {
    this.estimate = estimate;
    this.sparse = sparse;
    this.fenwick = sparse ? null : new DeviationFenwickTree(0, estimate);
    this.sparseStore = sparse ? new BoundedSparseDeviations(0, estimate) : null;
  }

  reset(
    total: number,
    sparse: boolean,
    estimate: number,
    prevItems?: readonly unknown[],
    nextItems?: readonly unknown[],
    keyPath?: PathSpec,
  ): void {
    this.sparse = sparse;
    this.estimate = estimate;
    if (sparse) {
      this.fenwick = null;
      if (!this.sparseStore) this.sparseStore = new BoundedSparseDeviations(total, estimate);
      else this.sparseStore.reset(total, estimate);
      if (!prevItems) this.unobserve();
      return;
    }

    const prevTree = this.fenwick;
    const nextTree = new DeviationFenwickTree(total, estimate);
    if (!prevItems) this.unobserve();
    if (prevTree && prevTree.length > 0 && total > 0 && prevItems && nextItems) {
      const prevLen = Math.min(prevTree.length, prevItems.length);
      const nextLen = Math.min(total, nextItems.length);

      // Fast path 1: pure append / tail truncate (shared prefix by reference).
      let prefixLen = 0;
      const minLen = Math.min(prevLen, nextLen);
      while (prefixLen < minLen && prevItems[prefixLen] === nextItems[prefixLen]) prefixLen++;
      if (prefixLen === minLen) {
        for (let i = 0; i < prefixLen; i++) {
          const dev = prevTree.pointQuery(i);
          if (dev !== 0) nextTree.add(i, dev);
        }
      } else {
        // Fast path 2: pure prepend (shared suffix by reference).
        const shift = nextLen - prevLen;
        let suffixMatch = shift > 0;
        if (suffixMatch) {
          for (let i = 0; i < prevLen; i++) {
            if (prevItems[i] !== nextItems[i + shift]) { suffixMatch = false; break; }
          }
        }
        if (suffixMatch) {
          for (let i = 0; i < prevLen; i++) {
            const dev = prevTree.pointQuery(i);
            if (dev !== 0) nextTree.add(i + shift, dev);
          }
        } else {
          // General path: transient non-retained map of non-zero measured deviations by surviving key.
          const devsByKey = new Map<RepeatKey, number>();
          for (let i = 0; i < prevLen; i++) {
            const dev = prevTree.pointQuery(i);
            if (dev !== 0) devsByKey.set(extractItemKey(prevItems[i], keyPath, i), dev);
          }
          if (devsByKey.size > 0) {
            for (let i = 0; i < nextLen; i++) {
              const dev = devsByKey.get(extractItemKey(nextItems[i], keyPath, i));
              if (dev !== undefined) nextTree.add(i, dev);
            }
          }
        }
      }
    }
    this.fenwick = nextTree;
    this.sparseStore = null;
  }

  pruneSparse(keepIndices: { has(index: number): boolean }, anchorIndex: number): number {
    if (!this.sparse || !this.sparseStore) return 0;
    return this.sparseStore.prune(keepIndices, anchorIndex);
  }

  syncObserved(
    doc: Document,
    rows: Iterable<RenderedRow>,
    onBatch: (deltaAboveAnchor: number) => void,
    anchorIndex: () => number,
  ): void {
    const shared = getDocumentObserver(doc);
    if (!shared) return;
    this.observedDoc = doc;

    const nextSet = new Set<Element>();
    for (const row of rows) {
      if (!row.element) continue;
      nextSet.add(row.element);
      shared.observe(row.element, {
        engine: this,
        index: row.index,
        onBatch,
        anchorIndex,
      });
    }
    for (const oldEl of this.observedElements) {
      if (!nextSet.has(oldEl)) shared.unobserve(oldEl);
    }
    this.observedElements = nextSet;
  }

  offsetOf(index: number): number {
    if (this.fenwick) return this.fenwick.offsetOf(index);
    if (this.sparseStore) return this.sparseStore.offsetOf(index);
    return index * this.estimate;
  }

  sizeOf(index: number): number {
    if (this.fenwick) return this.fenwick.sizeOf(index);
    if (this.sparseStore) return this.sparseStore.sizeOf(index);
    return this.estimate;
  }

  totalSize(): number {
    if (this.fenwick) return this.fenwick.totalSize();
    if (this.sparseStore) return this.sparseStore.totalSize();
    return 0;
  }

  indexAtOffset(y: number): number {
    if (this.fenwick) return this.fenwick.indexAtOffset(y);
    if (this.sparseStore) return this.sparseStore.indexAtOffset(y);
    return 0;
  }

  recordSize(index: number, height: number): number {
    if (this.fenwick) return this.fenwick.setHeight(index, height);
    if (this.sparseStore) return this.sparseStore.setHeight(index, height);
    return 0;
  }

  unobserve(): void {
    if (this.observedDoc) {
      const shared = docObservers.get(this.observedDoc);
      if (shared) {
        for (const el of this.observedElements) shared.unobserve(el);
      }
    }
    this.observedElements.clear();
  }

  dispose(): void {
    this.unobserve();
    this.observedDoc = null;
    this.fenwick = null;
    this.sparseStore = null;
  }
}

registerMeasuredEngine({
  create(estimate: number, sparse: boolean): MeasuredEngine {
    return new MeasuredEngineImpl(estimate, sparse);
  },
});
