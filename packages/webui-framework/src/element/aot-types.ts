// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Runtime interfaces for Build-time AOT Client JS compiled modules.
 *
 * Kept intentionally small and monomorphic so V8 stores compiled views and
 * leaf `<for>` rows with fixed hidden classes and minimal heap overhead.
 */

import type { ComponentStyles } from './style-catalog.js';
import type { PathSpec, CompiledShadowRootInit, VirtualPlanV1 } from '../template-types.js';

export type { ComponentStyles };

/** Static template HTML container registered with the Trusted Types `'webui'` policy. */
export interface AotHtmlBox {
  readonly h: string;
  /** Optional cold-parse fragment initializer (e.g. static localized text/attributes). */
  readonly i?: (fragment: DocumentFragment) => void;
}

/** Linked lexical scope frame for general `<for>` repeat items. */
export interface AotScope {
  /** Repeat item variable name (`itemVar`). */
  n: string;
  /** Current item value. */
  v: unknown;
  /** Enclosing `<for>` scope frame, if any. */
  p?: AotScope;
  /** Originating general `<for>` block spec (used for recursive cycle detection). */
  b?: AotBlockSpec;
  /** False while an SSR repeat item is preserved without its collection state. */
  k?: boolean;
  /** True when hydrated from partial projected SSR state. */
  pr?: boolean;
  /** Pending update mode (`0` = settled, `1` = scoped, `2` = full). */
  u?: 0 | 1 | 2;
}

/** Mutable ownership state for one raw HTML (`{{{...}}}`) binding. */
export interface AotRawState {
  e: Comment;
  v?: string;
}

/** Direct removable DOM event listener (zero per-binding closures). */
export interface AotListener extends EventListenerObject {
  readonly o: AotHost;
  readonly t: EventTarget;
  readonly e: string;
  readonly c: boolean;
  readonly m: (...args: unknown[]) => unknown;
  readonly d: 0 | 1 | string | boolean | number | null | readonly unknown[] | ((h: AotHost, m: (...args: unknown[]) => unknown, ev: Event, s?: AotScope) => void);
  readonly s: AotScope | undefined;
}

/** Compiled patch function for a general block or root section. */
export type AotPatchFn = (
  host: AotHost,
  view: AotView,
  scope: AotScope | undefined,
  dirtyRoot: string | undefined,
  requireKnown: boolean,
  full?: boolean,
) => void;

/** Compact data-driven descriptor for shared `_bm`/`_by` mount & hydrate functions. */
export type AotBlockDef = readonly [
  /** bit 0: hasCE, bit 1: isRoot, bit 2: needsEls, bit 3: isLazy */
  flags: number,
  /** total target slots (`txLen + attrEls.length`) */
  tc: number,
  /** SSR layout array (`0` if `!has_inner_bindings`) */
  layout?: readonly number[] | 0,
  /** mount placeholder slots in `_ms` format (`0` if none) */
  mountSlots?: readonly number[] | 0,
  /** element indices for `v.t[txLen + j] = el` (`0` = root, `>0` = `_e[k]`; `0` if none) */
  attrEls?: readonly number[] | 0,
  /** SSR text hydrate tuples `[parentIdx, staticSuccessor, markerBoundary, ...]` (`0` if none) */
  txHydrate?: readonly number[] | 0,
  /** conditional entries `[spec, parentIdx, beforeIdx, ...]` or lazy getter for rare cycle (`0` if none) */
  conds?: readonly (AotBlockSpec | string | number)[] | (() => readonly (AotBlockSpec | string | number)[]) | 0,
  /** event table for `_evs` OR `[_wr, eventsOr0, elemIdx, refName, ...]` (`0` if none) */
  wire?: readonly unknown[] | 0,
  /** repeat entries `[kind, spec, itemVar, keyFn, parentIdx, beforeIdx, colPath, colRead, ...]` (`0` if none) */
  reps?: readonly unknown[] | (() => readonly unknown[]) | 0,
  /** SSR hydration prime spec: `[_pr, slot, attrName, pathOr0, ...]` or callback (`0` if none) */
  prime?: readonly unknown[] | ((h: AotHost, v: AotView, s?: AotScope) => void) | 0,
  /** virtualized repeat plans: `[_vp, repIdx, plan, scrollRootIdxOrNeg1, stickyFnOr0, ...]` (`0` if none) */
  vp?: readonly unknown[] | 0,
];

/** Compiled general section descriptor (component root, `<if>`, or non-leaf `<for>`). */
export interface AotBlockSpec {
  readonly h: AotHtmlBox;
  m(
    host: AotHost,
    scope: AotScope | undefined,
    parent: AotView | undefined,
    container: (ParentNode & Node) | null,
    staging?: DocumentFragment | Element,
  ): AotView;
  y(
    host: AotHost,
    root: Node,
    scope: AotScope | undefined,
    rangeStart?: Node,
    rangeEnd?: Node | null,
  ): AotView;
  p: AotPatchFn;
  /** Present (`1`) when static HTML is empty (provisional empty-SSR `<if>` tracking). */
  readonly e?: 1;
  /** Compiler-verified `Object.is` row identity-skip flag (`3`). */
  readonly fs?: 3;
  /** Direct `<if lazy>` region IDs owned by this block (for trigger arming). */
  readonly lz?: readonly string[];
  /** Compact payload consumed by shared zero-closure `_bm`/`_by`/`_stM` functions. */
  readonly d?: AotBlockDef | number;
}

/** Compiler-emitted metadata for one `<if lazy>` region. */
export interface AotLazyRegionMeta {
  /** Trigger kind: `1` = intent, `2` = idle, `3` = eager, `4` (or omitted) = demand. */
  readonly t?: number;
  /** Owning component tag name (omitted when identical to the prefix before `::` in the region ID). */
  readonly o?: string;
  /** Condition root path names (`$prefetch(path)`). */
  readonly p?: readonly string[];
  /** Exclusive Link stylesheet hrefs (or numeric indices into `_rll` `hrefs` table) to preload. */
  readonly s?: readonly (string | number)[];
  /** Optional i18n scope IDs required by this region (re-prepared on reopen after `collectI18n`). */
  readonly i?: readonly string[];
}

/** Root section descriptor (`m` may be `0` when the compiler elided an SSR-only root). */
export type AotRootBlockSpec = Omit<AotBlockSpec, 'm'> & {
  readonly m: 0 | AotBlockSpec['m'];
};

/** Single-object monomorphic leaf `<for>` row (`n` = live root Element, `v` = last item). */
export interface AotLeafRow {
  n: Element;
  v: unknown;
}

/** Compiled fast leaf `<for>` row descriptor (zero `ScopeFrame`/`AotView` per row). */
export interface AotLeafSpec {
  m(item: unknown): AotLeafRow;
  p(row: AotLeafRow, item: unknown): void;
  y(startMarker: Comment, item: unknown, known: boolean): AotLeafRow | null;
}

export type AotKeyFn = 0 | ((item: unknown) => unknown);
export type AotKey = string | number;

/** Fast leaf `<for>` repeat state. */
export interface AotLeafRepeat {
  /** `0` = leaf row repeat. */
  readonly f: 0;
  readonly b: AotLeafSpec;
  readonly k: AotKeyFn;
  c: (ParentNode & Node) | null;
  a: Comment | null;
  readonly col: PathSpec;
  s?: AotScope;
  readonly rs: AotLeafRow[];
  ks: AotKey[];
  nk: AotKey[];
  mp?: Map<AotKey, number>;
  w?: boolean;
  y?: boolean;
  pr?: boolean;
  /** Optional compiled virtualizer plan (`VirtualPlanV1`). */
  vp?: VirtualPlanV1;
  /** Optional resolved scroll-root element for `vp.sr = [nodeIndex]`. */
  vs?: Element | null;
  /** Optional compiled AOT `virtual-sticky` row predicate (`vp.sk`). */
  vsk?: (host: AotHost, scope: AotScope) => boolean;
  /** Opaque runtime virtualizer host state owned by `aot-virtual.js`. */
  vh?: unknown;
  /** Tail DOM boundary node (`endM` during SSR hydration, then `s.es`) skipped by `_rn`/`lastViewNode`. */
  ve?: Node | null;
}

/** General `<for>` repeat state (supports nested `<if>`, `<for>`, custom elements, events, refs). */
export interface AotGeneralRepeat {
  /** `1` = general block repeat. */
  readonly f: 1;
  readonly b: AotBlockSpec;
  readonly iv: string;
  readonly k: AotKeyFn;
  c: (ParentNode & Node) | null;
  a: Comment | null;
  s?: AotScope;
  o: AotView;
  readonly col: PathSpec;
  readonly rs: AotView[];
  ks: AotKey[];
  nk: AotKey[];
  mp?: Map<AotKey, number>;
  w?: boolean;
  y?: boolean;
  r?: boolean;
  /** Optional compiled virtualizer plan (`VirtualPlanV1`). */
  vp?: VirtualPlanV1;
  /** Optional resolved scroll-root element for `vp.sr = [nodeIndex]`. */
  vs?: Element | null;
  /** Optional compiled AOT `virtual-sticky` row predicate (`vp.sk`). */
  vsk?: (host: AotHost, scope: AotScope) => boolean;
  /** Optional active `virtual-sticky` row view owned by `aot-virtual.js`. */
  vst?: AotView;
  /** Opaque runtime virtualizer host state owned by `aot-virtual.js`. */
  vh?: unknown;
  /** Tail DOM boundary node (`endM` during SSR hydration, then `s.es`) skipped by `_rn`/`lastViewNode`. */
  ve?: Node | null;
}

export type AotRepeat = AotLeafRepeat | AotGeneralRepeat;

/** Live view instance for a component root or general `<if>`/`<for>` block. */
export interface AotView {
  p?: AotView;
  c: (ParentNode & Node) | null;
  n: Node[];
  s?: AotScope;
  t: (Node | undefined)[];
  rw?: (AotRawState | undefined)[];
  cd: (AotView | Comment | undefined)[];
  rp: AotRepeat[];
  an?: Comment;
  rf?: (string | Node)[];
  ls?: AotListener | AotListener[];
  /** Multi-key batch to retry on the next actual edit, only set after a failed patch. */
  retryMask?: number;
  up: AotPatchFn;
}

import type { FormHydrationState } from '../form-preservation.js';

export type AotFormHooks = () => readonly [
  enter: (root: ShadowRoot | HTMLElement, host: HTMLElement, guard: boolean) => FormHydrationState,
  leave: (root: ShadowRoot | HTMLElement, host: HTMLElement, state: FormHydrationState, ok?: boolean) => void,
];

/** Top-level compiled AOT descriptor for one custom-element tag. */
export interface AotComponentSpec {
  readonly r: AotRootBlockSpec;
  readonly sd?: 1 | CompiledShadowRootInit;
  readonly tr?: readonly string[];
  readonly ta?: readonly string[];
  readonly ds?: readonly string[] | 1;
  readonly th?: 1;
  readonly fc?: AotFormHooks;
  readonly st?: 1;
  readonly nb?: 1;
  readonly hl?: 1;
  readonly se?: 1;
  /** Compiler-owned hydration/render work policy (`1`..`4`). */
  readonly wp?: 1 | 2 | 3 | 4;
  /** Present (`1`) when any block owns a `<if lazy>` conditional (mixed-CSS shadow domOnly). */
  readonly lo?: 1;
  readonly dk?: readonly string[];
  /** Optional parallel slot-equivalence group IDs for `dk` (emitted only when two roots share identical slots). */
  readonly dg?: readonly number[];
  /** Present (`1`) when root `r.p` accepts a 31-bit dirty-key bitmask (key `dk[i]` -> `1 << i`). */
  readonly bm?: 1;
  /** Static HTML boxes owned by this component, frozen and registered at `registerAotTemplates` time. */
  readonly bs?: readonly AotHtmlBox[];
}

/** Minimal host contract consumed by AOT runtime helpers. */
export interface AotHost extends HTMLElement {
  $ts?: Record<string, unknown>;
  $pr?: Set<string>;
  $ds?: Record<string, unknown>;
  $us?: boolean;
  $mp?: number;
  /** Relaxed partial-state flag during active render pass (restored to its prior value, which may be `undefined`, after a pass). */
  $x?: boolean | undefined;
  /** Lazy global-event lifecycle sync hook set only on hosts with `@window:*`/`@document:*` listeners (cleared to `undefined` when all global listeners are disposed). */
  $g?: ((this: AotHost) => void) | undefined;
  /** `hasAuthoredMember` */
  $a(key: string): boolean;
  /** `hasStateRoot` */
  $k(path: PathSpec, scope?: AotScope): boolean;
  /** `isPartialScope` */
  $i(path: PathSpec, scope?: AotScope): boolean;
  /** `withBootstrap` */
  $b(fn: () => void): void;
}
