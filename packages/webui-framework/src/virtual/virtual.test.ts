// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { strict as assert } from 'node:assert';
import { describe, test } from 'node:test';
import {
  RAIL_CENTER_PX,
  RAIL_GUARD_HIGH_PX,
  RAIL_GUARD_LOW_PX,
  SAFE_NATIVE_EXTENT_PX,
} from './types.js';

// Provide a minimal HTMLElement base in Node before importing browser modules.
if (typeof (globalThis as { HTMLElement?: unknown }).HTMLElement === 'undefined') {
  (globalThis as { HTMLElement?: unknown }).HTMLElement = class {};
}

const [{ DeviationFenwickTree }, { SegmentedRail }] = await Promise.all([
  import('./measured.js'),
  import('./rail.js'),
]);

/** Deterministic xorshift32 PRNG for reproducible property-based oracles. */
function makeRng(seed: number): () => number {
  let state = seed >>> 0;
  return () => {
    state ^= state << 13;
    state ^= state >>> 17;
    state ^= state << 5;
    return (state >>> 0) / 0x1_0000_0000;
  };
}

describe('DeviationFenwickTree (resident measured geometry)', () => {
  test('allocates exactly one Float64Array(N + 1) and matches prefix-sum oracle across DPRs', () => {
    const estimate = 48;
    const n = 250;
    const tree = new DeviationFenwickTree(n, estimate);
    assert.equal(tree.byteLength, 8 * (n + 1), 'backing store must be exactly 8*(N+1) bytes');

    const exact = new Float64Array(n).fill(estimate);
    const rng = makeRng(0xC0FFEE42);
    const dprs = [1, 1.25, 1.5, 2];

    for (let step = 0; step < 3000; step++) {
      const idx = Math.floor(rng() * n);
      const dpr = dprs[step % dprs.length];
      // Simulate realistic fractional CSS heights quantized to device pixels.
      const height = Math.round((20 + rng() * 180) * dpr) / dpr;
      const expectedDiff = height - exact[idx];
      const reportedDiff = tree.setHeight(idx, height);
      if (Math.abs(expectedDiff) >= 0.01) {
        assert.ok(
          Math.abs(reportedDiff - expectedDiff) < 1e-6,
          `step ${step}: diff ${reportedDiff} != ${expectedDiff}`,
        );
        exact[idx] = height;
      }

      if (step % 150 === 0) {
        let running = 0;
        for (let i = 0; i < n; i++) {
          assert.ok(Math.abs(tree.offsetOf(i) - running) < 1e-5, `offsetOf(${i}) drift`);
          assert.ok(Math.abs(tree.sizeOf(i) - exact[i]) < 1e-5, `sizeOf(${i}) drift`);
          // Verify binary lifting for start, midpoint, and just before end of every row.
          assert.equal(tree.indexAtOffset(running + 0.001), i);
          assert.equal(tree.indexAtOffset(running + exact[i] * 0.5), i);
          running += exact[i];
        }
        assert.ok(Math.abs(tree.totalSize() - running) < 1e-5, 'totalSize drift');
        assert.equal(tree.indexAtOffset(running + 100), n - 1);
      }
    }
  });

  test('scales to N = 100,000 with exact 8*(N+1) ArrayBuffer byte length', () => {
    const n = 100_000;
    const tree = new DeviationFenwickTree(n, 40);
    assert.equal(tree.byteLength, 8 * (n + 1));
    assert.equal(tree.totalSize(), 4_000_000);
    tree.setHeight(50_000, 120);
    assert.equal(tree.totalSize(), 4_000_080);
    assert.equal(tree.offsetOf(50_000), 2_000_000);
    assert.equal(tree.offsetOf(50_001), 2_000_120);
    assert.equal(tree.indexAtOffset(2_000_050), 50_000);
    assert.equal(tree.indexAtOffset(2_000_120), 50_001);
  });
});

describe('SegmentedRail (10M+ row scroll rail oracle)', () => {
  test('transparent 1:1 passthrough below SAFE_NATIVE_EXTENT_PX', () => {
    const rail = new SegmentedRail();
    const res = rail.sync(1200, 600, 500_000, 1000, 2000);
    assert.equal(res.rebased, false);
    assert.equal(res.logicalScrollTop, 1200);
    assert.equal(res.physicalScrollTop, 1200);
    assert.equal(res.physicalTopPx, 1000);
    assert.equal(res.physicalBottomPx, 498_000);
  });

  test('randomized wheel scrolls, guard-band rebases, and thumb jumps across 440M px maintain <= 1px anchor error', () => {
    const totalLogicalPx = 10_000_000 * 44; // 440,000,000 CSS px
    const vpH = 800;
    const rail = new SegmentedRail();
    const rng = makeRng(0xDEADBEEF);

    let physScroll = 0;
    let rebaseCount = 0;

    // 1. Continuous wheel scrolling forward across upper guard band triggers atomic rebase.
    for (let i = 0; i < 120; i++) {
      rail.lastInputKind = 0;
      physScroll += 100_000;
      const prevLogical = rail.logicalOriginPx + physScroll;
      const frame = rail.beginFrame(physScroll, vpH, totalLogicalPx);
      assert.ok(
        Math.abs(frame.logicalScrollTop - Math.min(totalLogicalPx - vpH, prevLogical)) <= 1,
        `continuous scroll logical mismatch at step ${i}`,
      );
      // Anchor screen invariant: logicalOriginPx + physicalScrollTop === logicalScrollTop.
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        `rebase anchor error > 1px at step ${i}`,
      );
      if (frame.rebased) {
        rebaseCount++;
        assert.ok(
          Math.abs(frame.physicalScrollTop - RAIL_CENTER_PX) <= 1,
          'rebase should re-center near RAIL_CENTER_PX',
        );
      }
      physScroll = frame.physicalScrollTop;
    }
    assert.ok(rebaseCount >= 1, 'expected at least one high guard-band rebase');

    // 2. Continuous wheel scrolling backward across lower guard band triggers atomic rebase.
    let lowRebases = 0;
    for (let i = 0; i < 60; i++) {
      rail.lastInputKind = 0;
      physScroll = Math.max(0, physScroll - 100_000);
      const frame = rail.beginFrame(physScroll, vpH, totalLogicalPx);
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        `low rebase anchor error > 1px`,
      );
      if (frame.rebased) lowRebases++;
      physScroll = frame.physicalScrollTop;
    }
    assert.ok(lowRebases >= 1, 'expected at least one low guard-band rebase');

    // 3. Discontinuous scrollbar thumb jumps across 0%..100%.
    const maxPhys = SAFE_NATIVE_EXTENT_PX - vpH;
    const maxLogical = totalLogicalPx - vpH;
    for (let trial = 0; trial < 50; trial++) {
      const ratio = rng();
      const targetPhys = Math.floor(ratio * maxPhys);
      rail.lastInputKind = 1;
      rail.lastPhysicalScrollTop = targetPhys > maxPhys / 2 ? 0 : maxPhys;
      const frame = rail.beginFrame(targetPhys, vpH, totalLogicalPx);
      const expectedLogical = ratio * maxLogical;
      assert.ok(
        Math.abs(frame.logicalScrollTop - expectedLogical) <= Math.max(2, maxLogical / maxPhys * 2),
        `thumb jump ratio ${ratio} mismatch`,
      );
      assert.ok(
        Math.abs((rail.logicalOriginPx + frame.physicalScrollTop) - frame.logicalScrollTop) <= 1,
        'thumb jump anchor invariant violated',
      );
    }

    // 4. Programmatic scrollToLogical to last row and first row.
    const toEnd = rail.scrollToLogical(maxLogical, vpH, totalLogicalPx, maxLogical - 440, totalLogicalPx);
    assert.equal(toEnd.logicalScrollTop, maxLogical);
    assert.ok(Math.abs((rail.logicalOriginPx + toEnd.physicalScrollTop) - maxLogical) <= 1);
    assert.equal(toEnd.physicalTotalPx, SAFE_NATIVE_EXTENT_PX);

    const toStart = rail.scrollToLogical(0, vpH, totalLogicalPx, 0, 880);
    assert.equal(toStart.logicalScrollTop, 0);
    assert.equal(toStart.physicalScrollTop, 0);
    assert.equal(rail.logicalOriginPx, 0);
    assert.ok(RAIL_GUARD_LOW_PX < RAIL_CENTER_PX && RAIL_CENTER_PX < RAIL_GUARD_HIGH_PX);
  });
});
