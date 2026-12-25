// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Shared runtime types for the WebUI element system.
 *
 * These types define the binding data structures that are created once during
 * hydration and then read on every reactive update.  Each binding holds a
 * direct DOM node reference so that updates can patch the DOM in O(1) per
 * binding without any tree walking or selector queries.
 *
 * ## Key concepts
 *
 * - **TemplateInstance** — a connected block of DOM with its bindings.  The
 *   root component has one instance; conditionals and repeat items each get
 *   their own nested instance.
 *
 * - **ScopeFrame** — a linked-list frame for repeat variable scoping.
 *   `@for(item of items)` creates a frame `{ name: 'item', value, parent }`.
 *   Nested repeats chain frames so inner bindings can resolve outer variables.
 */

import type {
  PathSpec,
  TemplateBlockMeta,
  TemplateBlockReference,
  TemplateMeta,
} from '../template.js';

/** Mutable ownership state for one raw HTML (`{{{...}}}`) text binding. */
export interface RawTextState {
  /** Closing ownership anchor for a raw HTML binding. */
  e: Comment;
  /** Last client-patched value, used to avoid repeat HTML parsing. */
  v?: string;
}

/** Attribute binding kind constants (matches compiled metadata). */
export const ATTR_KIND_ATTRIBUTE = 0;
export const ATTR_KIND_COMPLEX = 1;
export const ATTR_KIND_BOOLEAN = 2;
export const ATTR_KIND_TEMPLATE = 3;
export const ATTR_KIND_PROP_STRING = 4;
export const ATTR_KIND_PROP_BOOL = 5;
export const ATTR_KIND_PROP_BOOL_PRIME = 6;

/**
 * Return whether an element has a native property with this attribute name.
 *
 * Autonomous custom elements contain a hyphen and use attribute semantics
 * unless the template explicitly opts into a `:property` binding.
 */
export function hasNativeLiveProperty(element: Element, name: string): boolean {
  return !element.localName.includes('-') && name in element;
}

export interface ScopeFrame {
  name: string;
  value: unknown;
  parent?: ScopeFrame;
  /** False while an SSR repeat item is preserved without its collection state. */
  known?: boolean;
  /** True when hydrated from projected template-only state that may omit unread fields. */
  partial?: boolean;
  /** Pending repeat-row update mode (`0` = settled, `1` = scoped, `2` = full). */
  u?: 0 | 1 | 2;
}

export interface TemplateInstance {
  /** Compiled section metadata owning this instance's binding definitions. */
  meta: TemplateBlockMeta;
  /** Keeps an active hostless body's ordinary resource closure alive. */
  fragment?: TemplateMeta;
  scope?: ScopeFrame;
  parent?: TemplateInstance;
  container: (ParentNode & Node) | null;
  /** Movable block range or nodes tracked during a stylesheet-gated mount. */
  nodes: Node[];
  /**
   * Flat slot-table of target DOM nodes:
   * - `0 .. meta.tx.length - 1`: `Text` (or raw start `Comment`) per text run
   * - `meta.tx.length .. + meta.a.length - 1`: `Element` per attribute binding
   */
  targets: (Node | undefined)[];
  /** Allocated only when `meta.tx` contains raw HTML (`{{{...}}}`) bindings. */
  raws?: (RawTextState | undefined)[];
  /** Flat conditional slots aligned 1:1 with `meta.c`: active child or inactive anchor. */
  conds: CondSlot[];
  repeats: RepeatBinding[];
  /** Retained Comment anchor for an active empty-body conditional (`nodes.length === 0`). */
  anchor?: Comment;
  /** Flat alternating `[name, node, ...]` pairs for removable `w-ref` cleanup (no closures). */
  refs?: (string | Node)[];
  /** Direct listener(s) owned by this view; stored inline when there is one. */
  listeners?: TemplateEventListener | TemplateEventListener[];
}

/** A removable direct listener; the listener record is also its DOM callback. */
export interface TemplateEventListener extends EventListenerObject {
  readonly t: EventTarget;
  readonly e: string;
  readonly c?: boolean;
}

/**
 * Flat conditional slot entry aligned 1:1 with `TemplateInstance.meta.c`.
 * Holds the active `TemplateInstance`, an inactive `Comment` anchor, or `undefined`.
 */
export type CondSlot = TemplateInstance | Comment | undefined;

export type RepeatKey = string | number;

export interface RepeatKeyState {
  path: PathSpec;
  warned: boolean;
  keys: RepeatKey[];
  nextKeys: RepeatKey[];
  map: Map<RepeatKey, number>;
  /** Set while DOM moves are in flight so a thrown move forces DOM repair on the next sync. */
  d: boolean;
}

/** Repeat block tracking. */
export interface RepeatBinding {
  collection: PathSpec;
  itemVar: string;
  blockIndex: TemplateBlockReference;
  container: (ParentNode & Node) | null;
  start: Comment | null;
  scope?: ScopeFrame;
  owner: TemplateInstance;
  instances: TemplateInstance[];
  keyState?: RepeatKeyState;
  /** Set to true once the collection has been explicitly set by client code. */
  synced?: boolean;
  /** True while reconciling a partial SSR bootstrap collection. */
  partial?: boolean;
  /** True when every live row in `instances` is a known, non-partial uniform blueprint row. */
  bpUniform?: boolean;
}

/**
 * Minimal host interface for repeat operations.
 *
 * Repeat functions need access to host capabilities (value resolution,
 * block lookup, instance management) without depending on the full
 * WebUIElement class.
 */
export interface RepeatHost {
  $resolveValue(path: PathSpec, scope?: ScopeFrame): unknown;
  $hasStateRoot(path: PathSpec, scope?: ScopeFrame): boolean;
  /** Create, wire, and perform the first binding pass while detached. */
  $createBlockInstance(
    blockIndex: TemplateBlockReference,
    scope: ScopeFrame | undefined,
    parent: TemplateInstance,
    container: ParentNode & Node,
  ): TemplateInstance | null;
  $updateInstance(instance: TemplateInstance, requireKnownState?: boolean, root?: string): void;
  $removeInstance(instance: TemplateInstance): void;
  $rr?(
    rep: RepeatBinding,
    container: ParentNode & Node,
    noFallback?: boolean,
  ): boolean | void;
  /** Batch-mount & insert build-time blueprint rows `[start..end)` into `out[outStart..]` before `ref`. Returns new end or `-1`. */
  $mb?(
    rep: RepeatBinding,
    items: readonly unknown[],
    start: number,
    end: number,
    container: ParentNode & Node,
    out: TemplateInstance[],
    outStart: number,
    ref: Node | null,
    beforeInsert?: () => Node | null,
  ): number;
  /** Batch-patch dirty build-time blueprint rows in one hoisted pass. Returns `true` if handled. */
  $bp?(
    rep: RepeatBinding,
    instances: readonly TemplateInstance[],
    items: readonly unknown[],
    count: number,
    d0: number,
    d1: number,
    lo: number,
    hi: number,
  ): boolean;
  $changeStructure(): void;
  $insertInstanceBefore(ref: Node | null, container: ParentNode & Node, instance: TemplateInstance): void;
}
