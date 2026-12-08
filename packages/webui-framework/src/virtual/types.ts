// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared internal types and constants for `@microsoft/webui-framework/virtual/*`.
 *
 * Imported only by the opt-in virtual subpaths — never reachable from the
 * default `@microsoft/webui-framework` or `runtime.js` entry points.
 */

import type {
  RepeatBinding,
  RepeatKey,
  ScopeFrame,
  TemplateInstance,
} from '../element/types.js';
import type {
  TemplateBlockMeta,
  TemplateBlockReference,
  TemplateMeta,
  VirtualPlanV1,
  VirtualScrollToOptions,
  VirtualSeedV1,
} from '../template-types.js';

/** Safe native physical scroll extent in CSS px (well below Blink LayoutUnit limits). */
export const SAFE_NATIVE_EXTENT_PX = 8_000_000;
export const RAIL_GUARD_LOW_PX = 1_000_000;
export const RAIL_GUARD_HIGH_PX = 7_000_000;
export const RAIL_CENTER_PX = 4_000_000;

export const MAX_INTERACTION_LEASES = 8;
export const DEFAULT_REST_OVERSCAN = 2;
export const MAX_VELOCITY_LEADING_OVERSCAN = 16;
export const MAX_EXPLICIT_OVERSCAN = 64;

export const FLAG_PURE_FLAT_ROW = 1;
export const FLAG_NEEDS_RAIL = 2;
export const FLAG_HAS_STICKY = 4;
export const FLAG_IS_ARIA_GRID = 8;

export const MODE_FIXED = 0;
export const MODE_MEASURED = 1;
export const MODE_GRID = 2;

export const ANCHOR_START = 0;
export const ANCHOR_END = 1;

export const CONTAINER_BLOCK = 0;
export const CONTAINER_LIST = 1;
export const CONTAINER_TABLE_BODY = 2;
export const CONTAINER_GRID_2D = 3;

export const VIRTUAL_BASE_CSS =
  '[data-wv-spacer]{display:block;block-size:0;margin:0;padding:0;border:0;' +
  'list-style:none;pointer-events:none;user-select:none;contain:strict}' +
  'tr[data-wv-spacer]{display:table-row;contain:none}' +
  'tr[data-wv-spacer]>td{padding:0;border:0}' +
  'tr[data-wv-spacer]>td:empty{line-height:0}' +
  '[data-wv-probe]{position:fixed;inset:0;visibility:hidden;pointer-events:none;border:0;padding:0;margin:0;contain:strict}' +
  '[data-wv-spacer^="grid-"]{grid-column:1 / -1}' +
  '[data-wv-sticky]{position:sticky;inset-block-start:0;z-index:1}' +
  ':has(>[data-wv-spacer]){overflow-anchor:none}' +
  'table:has(>tbody>tr[data-wv-spacer]){table-layout:fixed}';

/** Internal surface of `TemplateElement` used by the virtual runtime. */
export interface VirtualHostElement extends HTMLElement {
  $meta?: TemplateMeta;
  $root?: TemplateInstance | null;
  $pathIndex?: Map<string, { texts: unknown[]; attrs: unknown[]; conds: unknown[]; repeats: RepeatBinding[] }> | string | null;
  $wildcardBindings?: { texts: unknown[]; attrs: unknown[]; conds: unknown[]; repeats: RepeatBinding[] } | null;
  $hasUnknownScopes?: boolean;
  $virtualInstalled?: 1;
  connectedCallback(): void;
  disconnectedCallback(): void;
  $whenRendered(): Promise<void>;
  $resolveValue(path: string, scope?: ScopeFrame): unknown;
  $hasStateRoot(path: string, scope?: ScopeFrame): boolean;
  $block(blockIndex: TemplateBlockReference, fragment?: TemplateMeta): TemplateBlockMeta | undefined;
  $createBlockInstance(
    blockIndex: TemplateBlockReference,
    scope: ScopeFrame | undefined,
    parent: TemplateInstance,
    container: ParentNode & Node,
  ): TemplateInstance | null;
  $updateInstance(bindings: { texts: unknown[]; attrs: unknown[]; conds: unknown[]; repeats: RepeatBinding[] }, requireKnownState?: boolean): void;
  $removeInstance(instance: TemplateInstance): void;
  $hydrate(
    ssrRoot: Node,
    meta: TemplateBlockMeta,
    scope?: ScopeFrame,
    rangeStart?: Node,
    rangeEnd?: Node | null,
  ): TemplateInstance;
  $wire(root: Node, meta: TemplateBlockMeta, scope?: ScopeFrame): TemplateInstance;
  $wireStructuralSlots(
    instance: TemplateInstance,
    meta: TemplateBlockMeta,
    elements: readonly (Node | undefined)[],
    pendingSlots: unknown[],
    pendingSlotCount: number,
  ): number;
  $hydrateRepeats(
    instance: TemplateInstance,
    repeats: NonNullable<TemplateBlockMeta['r']>,
    context: unknown,
  ): void;
  $buildPathIndex(): void;
  $disposeInstance(root: TemplateInstance, removeNodes: boolean, retainFragments?: boolean): void;
  $primeSSRStateForDeferral(): void;
  $conditionResolver(): (path: string, scope?: unknown) => unknown;
  $observableNames(): Set<string>;
  $usesTemplateState(root: string): boolean;
  $scrollToIndex(index: number, options?: VirtualScrollToOptions): Promise<boolean>;
  $scrollToKey(key: RepeatKey, options?: VirtualScrollToOptions): Promise<boolean>;
}

export interface RenderedRow {
  index: number;
  key: RepeatKey;
  instance: TemplateInstance;
  element: Element | null;
}

export interface MeasuredEngine {
  /** Reset/resize for a new total item count `n`, preserving prior measurements by surviving keyed indices. */
  reset(
    total: number,
    sparse: boolean,
    estimate: number,
    prevItems?: readonly unknown[],
    nextItems?: readonly unknown[],
    keyPath?: string,
  ): void;
  /** Prune departed sparse deviations before spacer writes; returns delta above `anchorIndex`. */
  pruneSparse(keepIndices: { has(index: number): boolean }, anchorIndex: number): number;
  /** Observe all currently materialized row elements (and unobserve departed ones). */
  syncObserved(
    doc: Document,
    rows: Iterable<RenderedRow>,
    onBatch: (deltaAboveAnchor: number) => void,
    anchorIndex: () => number,
  ): void;
  /** Unobserve all currently observed row elements without discarding cached measurements. */
  unobserve(): void;
  /** Return logical block offset of `index` in CSS px. */
  offsetOf(index: number): number;
  /** Return height of `index` in CSS px (measured or estimate). */
  sizeOf(index: number): number;
  /** Return total logical block size of `0..total` in CSS px. */
  totalSize(): number;
  /** Return 0-based index containing logical offset `y` (`0..total`). */
  indexAtOffset(y: number): number;
  /** Record a direct height measurement (returns delta vs prior height). */
  recordSize(index: number, height: number): number;
  /** Disconnect all observers and release references. */
  dispose(): void;
}

export interface MeasuredEngineFactory {
  create(estimate: number, sparse: boolean): MeasuredEngine;
}

export interface RailRebaseResult {
  readonly logicalScrollTop: number;
  readonly physicalScrollTop: number;
  readonly physicalTopPx: number;
  readonly physicalBottomPx: number;
  readonly physicalTotalPx: number;
  readonly rebased: boolean;
}

export interface RailFrameResult {
  readonly logicalScrollTop: number;
  readonly physicalScrollTop: number;
  readonly rebased: boolean;
}

export interface RailState {
  logicalOriginPx: number;
  lastPhysicalScrollTop: number;
  lastInputKind: 0 | 1;
  thumbDragging: boolean;
  /** Explicitly mark scrollbar thumb drag interaction start/end. */
  setThumbDragging(active: boolean): void;
  /** Advance rail once per scroll frame: resolves logicalScrollTop and rebases if needed. */
  beginFrame(
    physicalScrollTop: number,
    viewportHeight: number,
    totalLogicalPx: number,
  ): RailFrameResult;
  scrollToLogical(
    targetLogicalScrollTop: number,
    viewportHeight: number,
    totalLogicalPx: number,
    windowStartPx: number,
    windowEndPx: number,
  ): RailRebaseResult;
  toPhysicalOffset(logicalPx: number): number;
}

export interface RailEngineFactory {
  create(): RailState;
}

export interface GridViewportResult {
  readonly rowStart: number;
  readonly rowEnd: number;
  readonly colStart: number;
  readonly colEnd: number;
  readonly totalRows: number;
  readonly totalCols: number;
  readonly topPx: number;
  readonly bottomPx: number;
  readonly inlineStartPx: number;
  readonly inlineEndPx: number;
}

export interface GridHostState {
  readonly h: VirtualHostElement;
  readonly b: RepeatBinding;
  readonly p: VirtualPlanV1;
  readonly el: HTMLElement;
  readonly rs: number;
  readonly cs: number;
  readonly vh: number;
  readonly vw: number;
  readonly rt: boolean;
  readonly am: number;
  readonly ac: number;
  readonly ss: Element;
  readonly es: Element;
  readonly gs: Element[];
  readonly rm: Map<number, RenderedRow>;
  readonly gw: Map<number, HTMLElement>;
  readonly le: ReadonlyMap<RepeatKey, unknown>;
  readonly it: readonly unknown[];
  readonly ds: number;
  readonly tt: number;
}

export interface GridStrategy {
  computeWindow(
    s: GridHostState,
    totalCols: number,
    scrollTop: number,
    scrollLeft: number,
    rowOverscanLead: number,
    rowOverscanTrail: number,
  ): GridViewportResult;
  adoptSSR(
    s: GridHostState,
    seed: VirtualSeedV1 | undefined,
    anchor: Comment,
    endMarker: Comment | null,
    blockMeta: TemplateBlockMeta,
    staleMarkers: Node[],
  ): [Element, Element, Map<number, RenderedRow>, Map<number, HTMLElement>, GridViewportResult];
  reconcile(
    s: GridHostState,
    totalCols: number,
    window: GridViewportResult,
    dataChanged: boolean,
  ): [number, number];
  dispose(container: HTMLElement, rowWrappers: Map<number, HTMLElement>): void;
}
