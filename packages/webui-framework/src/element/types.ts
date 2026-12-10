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
  CompiledCondition,
  PathSpec,
  TemplateBlockMeta,
  TemplateBlockReference,
  TemplateMeta,
} from '../template.js';

/** Mutable ownership state for one raw HTML (`{{{...}}}`) text binding. */
export interface RawTextState {
  /** Closing ownership anchor for a raw HTML binding. */
  end: Comment;
  /** Last client-patched value, used to avoid repeat HTML parsing. */
  value?: string;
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
  conds: CondBinding[];
  repeats: RepeatBinding[];
  /** View-owned cleanup, including refs of removable blocks. */
  cleanups?: Array<(removeNodes: boolean) => void>;
  /** Direct listeners owned by this view, with shared dispatch code. */
  listeners?: TemplateEventListener[];
}

/** A removable direct listener; the listener record is also its DOM callback. */
export interface TemplateEventListener extends EventListenerObject {
  readonly target: EventTarget;
  readonly eventName: string;
}

/** Conditional block state. Visible blocks need no live DOM anchor. */
export interface CondBinding {
  condition: CompiledCondition;
  blockIndex: TemplateBlockReference;
  anchor: Comment | null;
  owner: TemplateInstance;
  /** Undefined is an absent SSR view not yet reconciled; null is known inactive. */
  instance: TemplateInstance | null | undefined;
}

export type RepeatKey = string | number;

export interface RepeatKeyState {
  path: PathSpec;
  warned: boolean;
  keys: RepeatKey[];
  nextKeys: RepeatKey[];
  map: Map<RepeatKey, TemplateInstance | null>;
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
  /** Compiled row topology has no top-level structural or raw-HTML ranges. */
  fixed?: boolean;
  /** Set to true once the collection has been explicitly set by client code. */
  synced?: boolean;
  /** True while reconciling a partial SSR bootstrap collection. */
  partial?: boolean;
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
  $updateInstance(instance: TemplateInstance, requireKnownState?: boolean): void;
  $removeInstance(instance: TemplateInstance): void;
  $changeStructure(removedFrom?: TemplateInstance): void;
  $insertInstanceAfter(cursor: Node | null, container: ParentNode & Node, instance: TemplateInstance): Node | null;
}
