// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Opt-in segmented physical scroll rail (`@microsoft/webui-framework/virtual/rail.js`).
 *
 * Keeps native physical scroll dimensions within `SAFE_NATIVE_EXTENT_PX` (8M px)
 * while preserving 1:1 native 120 Hz scroll physics during continuous scrolling
 * and proportional scrollbar thumb dragging across datasets exceeding 8M CSS px
 * (e.g. 10M+ sparse rows).
 */

import { registerRailEngine } from './fixed.js';
import {
  RAIL_CENTER_PX,
  RAIL_GUARD_HIGH_PX,
  RAIL_GUARD_LOW_PX,
  SAFE_NATIVE_EXTENT_PX,
  type RailFrameResult,
  type RailRebaseResult,
  type RailState,
} from './types.js';

export class SegmentedRail implements RailState {
  logicalOriginPx = 0;
  lastPhysicalScrollTop = 0;
  lastInputKind: 0 | 1 = 0;

  beginFrame(
    physicalScrollTop: number,
    viewportHeight: number,
    totalLogicalPx: number,
  ): RailFrameResult {
    const vpH = Math.max(1, viewportHeight);
    if (totalLogicalPx <= SAFE_NATIVE_EXTENT_PX) {
      this.logicalOriginPx = 0;
      const clamped = Math.max(0, physicalScrollTop);
      this.lastPhysicalScrollTop = clamped;
      return {
        logicalScrollTop: clamped,
        physicalScrollTop: clamped,
        rebased: false,
      };
    }

    const maxLogicalScroll = Math.max(0, totalLogicalPx - vpH);
    const maxPhysicalScroll = Math.max(1, SAFE_NATIVE_EXTENT_PX - vpH);
    const clampedPhys = Math.max(0, Math.min(maxPhysicalScroll, physicalScrollTop));
    const jumpDelta = Math.abs(clampedPhys - this.lastPhysicalScrollTop);

    // Detect discontinuous scrollbar thumb drag (> 2 * viewportHeight in one tick without wheel/key).
    const isThumbJump = jumpDelta > vpH * 2 && this.lastInputKind !== 0;
    let logicalScrollTop: number;
    let rebased = false;
    let nextPhys = clampedPhys;

    if (isThumbJump) {
      const ratio = clampedPhys / maxPhysicalScroll;
      logicalScrollTop = Math.max(0, Math.min(maxLogicalScroll, ratio * maxLogicalScroll));
      const centeredOrigin = clampOrigin(logicalScrollTop - RAIL_CENTER_PX, totalLogicalPx);
      this.logicalOriginPx = centeredOrigin;
      nextPhys = Math.max(0, Math.min(maxPhysicalScroll, logicalScrollTop - centeredOrigin));
      rebased = Math.abs(nextPhys - clampedPhys) > 0.5;
    } else {
      logicalScrollTop = Math.max(0, Math.min(maxLogicalScroll, this.logicalOriginPx + clampedPhys));
      const needsLowRebase = clampedPhys < RAIL_GUARD_LOW_PX && this.logicalOriginPx > 0;
      const needsHighRebase =
        clampedPhys > RAIL_GUARD_HIGH_PX &&
        this.logicalOriginPx + SAFE_NATIVE_EXTENT_PX < totalLogicalPx;

      if (needsLowRebase || needsHighRebase) {
        const nextOrigin = clampOrigin(logicalScrollTop - RAIL_CENTER_PX, totalLogicalPx);
        if (nextOrigin !== this.logicalOriginPx) {
          this.logicalOriginPx = nextOrigin;
          nextPhys = Math.max(0, Math.min(maxPhysicalScroll, logicalScrollTop - nextOrigin));
          rebased = true;
        }
      }
    }

    this.lastPhysicalScrollTop = nextPhys;
    this.lastInputKind = 1;
    return { logicalScrollTop, physicalScrollTop: nextPhys, rebased };
  }

  sync(
    physicalScrollTop: number,
    viewportHeight: number,
    totalLogicalPx: number,
    windowStartPx: number,
    windowEndPx: number,
  ): RailRebaseResult {
    const frame = this.beginFrame(physicalScrollTop, viewportHeight, totalLogicalPx);
    if (totalLogicalPx <= SAFE_NATIVE_EXTENT_PX) {
      const topPx = Math.max(0, windowStartPx);
      const bottomPx = Math.max(0, totalLogicalPx - Math.max(topPx, windowEndPx));
      return {
        ...frame,
        physicalTopPx: topPx,
        physicalBottomPx: bottomPx,
        physicalTotalPx: totalLogicalPx,
      };
    }
    const physStart = this.toPhysicalOffset(windowStartPx);
    const physEnd = Math.max(physStart, this.toPhysicalOffset(windowEndPx));
    return {
      ...frame,
      physicalTopPx: physStart,
      physicalBottomPx: Math.max(0, SAFE_NATIVE_EXTENT_PX - physEnd),
      physicalTotalPx: SAFE_NATIVE_EXTENT_PX,
    };
  }

  scrollToLogical(
    targetLogicalScrollTop: number,
    viewportHeight: number,
    totalLogicalPx: number,
    windowStartPx: number,
    windowEndPx: number,
  ): RailRebaseResult {
    const vpH = Math.max(1, viewportHeight);
    const maxLogicalScroll = Math.max(0, totalLogicalPx - vpH);
    const clampedLogical = Math.max(0, Math.min(maxLogicalScroll, targetLogicalScrollTop));

    if (totalLogicalPx <= SAFE_NATIVE_EXTENT_PX) {
      this.logicalOriginPx = 0;
      this.lastPhysicalScrollTop = clampedLogical;
      return {
        logicalScrollTop: clampedLogical,
        physicalScrollTop: clampedLogical,
        physicalTopPx: Math.max(0, windowStartPx),
        physicalBottomPx: Math.max(0, totalLogicalPx - Math.max(windowStartPx, windowEndPx)),
        physicalTotalPx: totalLogicalPx,
        rebased: false,
      };
    }

    const nextOrigin = clampOrigin(clampedLogical - RAIL_CENTER_PX, totalLogicalPx);
    const rebased = nextOrigin !== this.logicalOriginPx;
    this.logicalOriginPx = nextOrigin;
    const maxPhysicalScroll = Math.max(1, SAFE_NATIVE_EXTENT_PX - vpH);
    const nextPhys = Math.max(0, Math.min(maxPhysicalScroll, clampedLogical - nextOrigin));
    this.lastPhysicalScrollTop = nextPhys;

    const physStart = Math.max(0, Math.min(SAFE_NATIVE_EXTENT_PX, windowStartPx - nextOrigin));
    const physEnd = Math.max(physStart, Math.min(SAFE_NATIVE_EXTENT_PX, windowEndPx - nextOrigin));
    return {
      logicalScrollTop: clampedLogical,
      physicalScrollTop: nextPhys,
      physicalTopPx: physStart,
      physicalBottomPx: Math.max(0, SAFE_NATIVE_EXTENT_PX - physEnd),
      physicalTotalPx: SAFE_NATIVE_EXTENT_PX,
      rebased,
    };
  }

  toPhysicalOffset(logicalPx: number): number {
    return Math.max(0, Math.min(SAFE_NATIVE_EXTENT_PX, logicalPx - this.logicalOriginPx));
  }

  reset(): void {
    this.logicalOriginPx = 0;
    this.lastPhysicalScrollTop = 0;
    this.lastInputKind = 0;
  }
}

function clampOrigin(origin: number, totalLogicalPx: number): number {
  const maxOrigin = Math.max(0, totalLogicalPx - SAFE_NATIVE_EXTENT_PX);
  if (origin <= 0) return 0;
  if (origin >= maxOrigin) return maxOrigin;
  return origin;
}

registerRailEngine({
  create(): RailState {
    return new SegmentedRail();
  },
});
