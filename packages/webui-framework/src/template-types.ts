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

export type CompiledAttrPart = string | [path: string];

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
  v: (path: string, s?: unknown) => unknown,
  s: unknown,
  t: (value: unknown) => boolean,
) => boolean;
export type ConditionPlan = readonly (number | string | boolean)[];
export type PlannedCondition = [plan: ConditionPlan, paths: string[]];
export type SerializedCompiledCondition = PlannedCondition;
export type CompiledCondition = [fn: CompiledConditionFn, paths: string[]] | PlannedCondition;
export type TemplateCondition = CompiledCondition;
/** Local block index or an independently delivered template-fragment identity. */
export type TemplateBlockReference = number | string;
/**
 * Lazy region prefetch trigger: 1 intent, 2 idle, 3 eager (the task after
 * hydration), 4 demand (activation or explicit `$prefetch()` only).
 */
export type LazyTrigger = 1 | 2 | 3 | 4;
export type CompiledConditionalMeta = [
  condition: TemplateCondition,
  blockIndex: TemplateBlockReference,
  slot: TemplateSlot,
  /** Present only on lazy regions, whose `blockIndex` is the region identity. */
  trigger?: LazyTrigger,
];

export type CompiledAttrMeta =
  | [name: string, kind: 0, value: string]
  | [name: string, kind: 1, value: string]
  | [name: string, kind: 2, condition: TemplateCondition]
  | [name: string, kind: 3, parts: CompiledAttrPart[]]
  | [name: string, kind: 4, value: string]
  | [name: string, kind: 5 | 6, condition: TemplateCondition];

export type CompiledRepeatMeta = [
  collection: string,
  itemVar: string,
  blockIndex: TemplateBlockReference,
  slot: TemplateSlot,
  keyPath?: string,
];
export type CompiledEventArg =
  | ['e']
  | ['p', string]
  | ['s', string]
  | ['n', number]
  | ['b', number]
  | ['z'];
export type CompiledEventArgs = CompiledEventArg[];
export type CompiledEventBindingMeta = [
  handler: string,
  args: CompiledEventArgs,
  target: TemplateNodeIndex,
  usesEvent?: 1,
];
export type CompiledEventGroupMeta = [name: string, bindings: CompiledEventBindingMeta[]];

/**
 * Pre-order static element topology, starting with the section root. Each
 * shape is twice the element's direct static element-child count, plus an
 * ownership bit.
 */
export type CompiledSSRLayout = [
  rootShape: number,
  ...elements: number[],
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
  eg?: CompiledEventGroupMeta[];
}

export const TEMPLATE_META_VERSION = 7;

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
  /** Flat table of local conditional and repeat bodies, indexed from this owner. */
  b?: TemplateBlockMeta[];
  re?: [string, string, CompiledEventArgs][];
  /** Component-level state roots referenced by template bindings. */
  tr?: string[];
  /** Descendant state roots captured from bootstrap for client-created children (`1` forwards all bootstrap keys). */
  ds?: readonly string[] | 1;
  /** Shared reactive root for a compiler-proven fully covered flat section. */
  rp?: string;
  /** Observed host attributes index-aligned with `tr`; omitted for derived names. */
  ta?: string[];
  /**
   * Shadow DOM configuration: `1` for a plain open shadow root, or a
   * pre-compiled `ShadowRootInit` object passed directly to `attachShadow`.
   */
  sd?: 1 | CompiledShadowRootInit;
  /** Internal compiler-owned dormant TemplateElement host flag. */
  th?: boolean | 1;
  /**
   * Compiler-owned work policy: `1` defers SSR hydration by viewport;
   * `2` couples hydration to browser-managed lazy rendering relevance;
   * `3` defers the component module graph until interaction; `4` also applies
   * browser-managed lazy rendering before that interaction.
   */
  wp?: 1 | 2 | 3 | 4;
}
