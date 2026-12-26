// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Template type definitions — shared across packages without pulling in
 * the global `Window` augmentation from `template.ts`.
 *
 * These tuple shapes mirror the compact payload emitted by the Rust parser.
 * Keep them allocation-light and stable: the browser runtime indexes directly
 * into these arrays on hot hydration/update paths.
 */

/**
 * Single-segment path string or pre-split multi-segment array stored in
 * `TemplateMeta.p` so runtime resolution walks segments without slicing.
 */
export type PathSpec = string | readonly string[];

/** Integer index into the owning `TemplateMeta.p` path-segment table. */
export type PathRef = number;

/**
 * Static dependency entry for one root key inside a compiled section.
 *
 * Non-negative integers name direct slots (`tx`, `a`, `c`, `c+descend`, `r`);
 * negative integers encode pure-descent child blocks (`k = ~s`, `0..c.length-1`
 * for conditionals and `c.length..c.length+r.length-1` for repeats) in reverse
 * document order so stack pushes visit children in document order.
 */
export type CompiledDepEntry = readonly number[];

export type CompiledDepMap = Readonly<Record<string, CompiledDepEntry>>;

export type CompiledAttrPart = string | number;

/**
 * Pre-order index of an element within one compiled section's static HTML.
 *
 * `0` is the section root; elements are numbered `1..N` in the order a
 * depth-first walk of `h` meets them.  Each section — the root template and
 * every `<if>` / `<for>` block — numbers independently, and hydration rebuilds
 * the same numbering from the server-rendered DOM, so a binding resolves by
 * array index instead of by walking a path of child offsets.
 */
export type TemplateNodeIndex = number;

/**
 * A dynamic insertion point in marker-free template HTML.
 *
 * `order` disambiguates text, conditional, and repeat bindings removed at the
 * same static child offset. It starts at zero for each `(parentIndex,
 * beforeIndex)` pair, is omitted for the first binding, and has no ordering
 * meaning between different pairs.
 */
export type TemplateSlot = [
  parentIndex: TemplateNodeIndex,
  beforeIndex: number,
  order?: number,
];
export type CompiledTextRunMeta = [
  slot: TemplateSlot,
  parts: CompiledAttrPart[],
  raw?: 0 | 1,
  staticSuccessor?: number,
];
export type CompiledAttrGroupMeta = [
  target: TemplateNodeIndex,
  start: number,
  count: number,
];

/**
 * A compiled condition pairs a build-time plan with its reactive dependency
 * paths. Explicit JavaScript registrations may supply function values instead.
 */
export type CompiledConditionFn = (
  v: (path: PathRef, s?: unknown) => unknown,
  s: unknown,
  t: (value: unknown) => boolean,
) => boolean;
export type ConditionPlan = readonly (number | string | boolean)[];
export type PlannedCondition = [plan: ConditionPlan, paths: readonly PathRef[]];
export type CompiledCondition = [fn: CompiledConditionFn, paths: readonly PathRef[]] | PlannedCondition;
/** Local block index or an independently delivered template-fragment identity. */
export type TemplateBlockReference = number | string;
/**
 * Lazy region prefetch trigger: 1 intent, 2 idle, 3 eager (the task after
 * hydration), 4 demand (activation or explicit `$prefetch()` only).
 */
export type LazyTrigger = 1 | 2 | 3 | 4;
export type CompiledConditionalMeta = [
  condition: CompiledCondition,
  blockIndex: TemplateBlockReference,
  slot: TemplateSlot,
  /** Present only on lazy regions, whose `blockIndex` is the region identity. */
  trigger?: LazyTrigger,
];

export type CompiledAttrMeta =
  | [name: string, kind: 0, value: PathRef]
  | [name: string, kind: 1, value: PathRef]
  | [name: string, kind: 2, condition: CompiledCondition]
  | [name: string, kind: 3, parts: CompiledAttrPart[]]
  | [name: string, kind: 4, value: PathRef]
  | [name: string, kind: 5 | 6, condition: CompiledCondition];

export type CompiledRepeatMeta = [
  collection: PathRef,
  itemVar: string,
  blockIndex: TemplateBlockReference,
  slot: TemplateSlot,
  keyPath?: PathRef,
];
export type CompiledEventArg =
  | ['e']
  | ['p', string]
  | ['s', string]
  | ['n', number]
  | ['b', number]
  | ['z'];
export type CompiledEventArgs = CompiledEventArg[];
/** Bitmask for compiled `@event` listener modifiers (`1` = capture, `2` = passive). */
export type EventListenerFlags = 1 | 2 | 3;

export type CompiledEventBindingMeta = [
  handler: string,
  args: CompiledEventArgs,
  target: TemplateNodeIndex,
  usesEvent?: 1,
];
export type CompiledEventGroupMeta = [
  name: string,
  bindings: CompiledEventBindingMeta[],
  flags?: EventListenerFlags,
];

/**
 * Pre-order static element topology, starting with the section root. Each
 * shape is twice the element's direct static element-child count, plus an
 * ownership bit.
 */
export type CompiledSSRLayout = [
  rootShape: number,
  ...elements: number[],
];

export const VIRTUAL_PLAN_VERSION = 1;

export interface VirtualPlanV1 {
  /** Schema version; compiler and runtime must match (`1`). */
  readonly v: typeof VIRTUAL_PLAN_VERSION;
  /** Index into `meta.r` (leaving `CompiledRepeatMeta` untouched). */
  readonly r: number;
  /** 0 = fixed 1D, 1 = measured 1D, 2 = fixed 2D uniform grid. */
  readonly m: 0 | 1 | 2;
  /** Row pitch value (CSS px by default, or in `ru` units when `ru` is set). */
  readonly rs: number;
  /** Optional CSS length unit for `rs` (omitted for `px`). */
  readonly ru?: string;
  /** 0 = immediate parent, 1 = window, compiled `[TemplateNodeIndex]`, or enclosing ancestor static ID. */
  readonly sr: 0 | 1 | readonly [ancestorIndex: TemplateNodeIndex] | string;
  /** 0 = start, 1 = end. */
  readonly an: 0 | 1;
  /** 0 = block, 1 = list, 2 = table-body, 3 = grid-2d. */
  readonly ck: 0 | 1 | 2 | 3;
  /** Bitmask: 1 = PURE_FLAT_ROW, 2 = NEEDS_RAIL, 4 = HAS_STICKY, 8 = IS_ARIA_GRID. */
  readonly fl: number;
  /** Optional static column span for `table-body` inert spacers. */
  readonly tc?: number;
  /** Optional 2D column pitch value (mode 2 only; CSS px or in `cu` units). */
  readonly cs?: number;
  /** Optional CSS length unit for `cs` (omitted for `px`). */
  readonly cu?: string;
  /** Optional 2D columns path or literal (mode 2 only). */
  readonly cp?: string | number;
  /** Optional sparse total count state path (`virtual-count`). */
  readonly ct?: string;
  /** Optional sparse window start state path (`virtual-start`). */
  readonly st?: string;
  /** Optional sparse `@virtual-range` handler spec (`[handlerName, args]`). */
  readonly rh?: readonly [handler: string, args: CompiledEventArgs];
  /** Optional explicit overscan override (`0..=64`). */
  readonly ov?: number;
  /** Optional compiled `PlannedCondition` identifying `virtual-sticky` rows. */
  readonly sk?: PlannedCondition;
}

export const VIRTUAL_SEED_VERSION = 1;

export interface VirtualSeedV1 {
  readonly v: typeof VIRTUAL_SEED_VERSION;
  readonly id: number;
  readonly start: number;
  readonly count: number;
  readonly total: number;
  readonly topPx: number;
  readonly bottomPx: number;
  readonly grid?: readonly [
    colStart: number,
    colCount: number,
    totalCols: number,
    inlineStartPx: number,
    inlineEndPx: number,
  ];
  readonly stickyIndex?: number;
}

export interface VirtualRangeDetail {
  readonly start: number;
  readonly end: number;
  readonly overscanStart: number;
  readonly overscanEnd: number;
  readonly total: number;
}

export interface VirtualScrollToOptions {
  readonly align?: 'start' | 'center' | 'end' | 'nearest';
  readonly behavior?: ScrollBehavior;
  readonly focus?: boolean;
  /** Select a specific repeat when a host contains multiple virtualized lists (0-based repeat index or container/scroll-root element). */
  readonly target?: number | Element;
}

export interface VirtualFocusRecoveredDetail {
  readonly deletedKey: string | number;
  readonly targetIndex: number;
  readonly targetKey?: string | number;
}

/**
 * Build-time compiled fast-row blueprint for a single-root, effect-free,
 * custom-element-free `fs === 3` repeat body block:
 * - `ops`: DOM element walk steps from cloned root (`slots[0] = el`);
 *   `o >= 0` => `slots[o].firstElementChild`, `o < 0` => `slots[~o].nextElementSibling`.
 * - `txS`: slot index for each `meta.tx[i]` parent (`targets[i] = slots[txS[i]].firstChild`).
 * - `aS`: slot index for each `meta.a[j]` element (`targets[txLen + j] = slots[aS[j]]`).
 * - `tk`: item property name for each `meta.tx[i]`.
 * - `ak`: item property name for each `meta.a[j]`.
 * - `am`: attribute mode per `meta.a[j]`: `0` = string, `1` = bool, `2` = inverted bool.
 */
export type CompiledBlueprintMeta = readonly [
  ops: readonly number[],
  txS: readonly number[],
  aS: readonly number[],
  tk: readonly string[],
  ak: readonly string[],
  am: readonly number[],
];

export interface TemplateBlockMeta {
  /** Compiled owner refs using the same element ordinal space. */
  rf?: [name: string, target: TemplateNodeIndex][];
  /** Hostless external section identity and its owning template. */
  f?: string;
  o?: string;
  /** Marks a publicly addressable deferred body rather than an internal block. */
  e?: 1;
  h: string;
  /** Required for SSR adoption; client-only mounting does not use this layout. */
  l?: CompiledSSRLayout;
  tx?: CompiledTextRunMeta[];
  a?: CompiledAttrMeta[];
  ag?: CompiledAttrGroupMeta[];
  c?: CompiledConditionalMeta[];
  r?: CompiledRepeatMeta[];
  /** Additive compile-time virtualization plans; absent on ordinary templates. */
  vp?: readonly VirtualPlanV1[];
  eg?: CompiledEventGroupMeta[];
  /** Per-section static multi-root dependency map (direct slots + child-block descent mask). */
  dp?: CompiledDepMap;
  /** Present (`1`) when this section or a nested block contains live form controls or form-control property bindings. */
  fc?: 1;
  /**
   * Build-time `<for>` row identity-skip capability:
   * - `3`: compiler-verified that no native live properties (`:value`, `:checked`, ...)
   *   read `itemVar` or any derived nested loop alias — collection-only updates
   *   skip any reused row whose item satisfies `Object.is(prevItem, nextItem)`
   *   (WebUI's immutable-item contract; replace the item object when its fields change).
   * - `1 | 2`: legacy v8 skip hints emitted before nested derived-alias live-input
   *   verification; reconciled conservatively without object skipping.
   * - absent: uncompiled/legacy metadata or contains native live-property item
   *   bindings — never skip reused rows.
   */
  fs?: 1 | 2 | 3;
  /** Build-time fast-row blueprint tuple (`[ops, txS, aS, tk, ak, am]`) for eligible `fs === 3` repeat blocks. */
  bp?: CompiledBlueprintMeta;
}

export const TEMPLATE_META_VERSION = 8;

/**
 * Pre-compiled `ShadowRootInit` dictionary emitted by the compiler whenever a
 * component authors Declarative Shadow DOM options beyond `shadowrootmode="open"`.
 * Passed directly to `Element.prototype.attachShadow` with zero runtime decoding
 * or per-instance allocation.
 */
export interface CompiledShadowRootInit extends ShadowRootInit {
  readonly mode: 'open';
  readonly delegatesFocus?: true;
  readonly clonable?: true;
  readonly serializable?: true;
  readonly referenceTarget?: string;
}

export interface TemplateMeta extends TemplateBlockMeta {
  /** Current compiled-template format; compiler and runtime must match. */
  v: typeof TEMPLATE_META_VERSION;
  /** Direct compiled component dependencies; absent is empty. */
  d?: readonly string[];
  /** Pack URLs of the lazy regions whose conditions this template contains. */
  lp?: Readonly<Record<string, string>>;
  /**
   * Link builds only: for each region in `lp`, the base-relative stylesheet
   * paths its pack registers, so they can download beside the pack.
   */
  lc?: Readonly<Record<string, readonly string[]>>;
  /** Bundled JS module chunk hrefs for `assets-only` / `compile` lazy prefetch. */
  lm?: Readonly<Record<string, readonly string[]>>;
  /** Flat table of local conditional and repeat bodies, indexed from this owner. */
  b?: TemplateBlockMeta[];
  re?: [string, string, CompiledEventArgs, EventListenerFlags?][];
  /** Component-level state roots referenced by template bindings. */
  tr?: string[];
  /** Descendant state roots captured from bootstrap for client-created children (`1` forwards all bootstrap keys). */
  ds?: readonly string[] | 1;
  /** Deduplicated per-owner path table (`string` for 1-segment, `string[]` for dotted paths). */
  p?: readonly PathSpec[];
  /** Observed host attributes index-aligned with `tr`; omitted for derived names. */
  ta?: string[];
  /**
   * Shadow DOM configuration: `1` for a plain open shadow root, or a
   * pre-compiled `ShadowRootInit` object passed directly to `attachShadow`.
   */
  sd?: 1 | CompiledShadowRootInit;
  /** Internal compiler-owned dormant TemplateElement host flag. */
  th?: boolean | 1;
  /** True (`1`) when root `h` was elided from SSR `#webui-data` for a proven SSR-only component. */
  se?: 1;
  /**
   * Compiler-owned work policy: `1` defers SSR hydration by viewport;
   * `2` couples hydration to browser-managed lazy rendering relevance;
   * `3` defers the component module graph until interaction; `4` also applies
   * browser-managed lazy rendering before that interaction.
   */
  wp?: 1 | 2 | 3 | 4;
}

declare global {
  interface WebUIRuntimeGlobal {
    /**
     * Base URL or path, ending in `/`, of compiler-emitted assets when they are
     * not served relative to the document. It may be relative to the document.
     */
    assetBase?: string;
    buildId?: string;
    /** Hex bitset of compiled templates this document holds. */
    inventory?: string;
    styleInventory?: string;
    inventoryEpoch?: number;
    /** CSP nonce for scripts and styles the runtime inserts. */
    nonce?: string;
    state?: Record<string, unknown>;
    templates?: Record<string, TemplateMeta>;
    componentAssetStyles?: Record<string, readonly string[]>;
    templateHostExclusions?: Set<string>;
    componentStyles?: import('./element/style-catalog.js').ComponentStyles;
    [key: string]: unknown;
  }

  interface Window {
    /** Consolidated SSR metadata loaded from `#webui-data` or partial responses. */
    __webui?: WebUIRuntimeGlobal;
    __webuiDocumentLinks?: typeof import('./element/styles.js').documentLinks;
    __webuiCaptureStyles?: (nodes: ArrayLike<Node>) => void;
    __webuiRegisterComponentStyles?: (
      value: unknown,
      resident?: () => ReadonlyMap<string, HTMLLinkElement> | undefined,
    ) => Promise<void> | undefined;
    __webuiPrepareTemplates?: (templates: Record<string, unknown>) => void;
    __webuiPrepareResources?: (
      ids: readonly string[],
      priority?: RequestPriority,
    ) => Promise<void> | undefined;
    __webuiPreloadStyles?: (
      hrefs: readonly string[],
      priority?: RequestPriority,
    ) => Promise<void> | undefined;
  }
}
