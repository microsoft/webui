// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Hydration marker utilities for zero-DOM-mutation in-place hydration.
 *
 * The WebUI handler plugin emits lightweight HTML comment markers around
 * structural boundaries (for-loops and if-conditions). These utilities
 * walk markers and locate elements so the hydration path can wire
 * bindings in-place without reparenting DOM nodes.
 *
 * Marker format:
 *   <!--wr-->   repeat block start
 *   <!--/wr-->  repeat block end
 *   <!--wi-->   repeat item boundary
 *   <!--wc-->   conditional block start
 *   <!--/wc-->  conditional block end
 *   <!--wo-->   route outlet start
 *   <!--/wo-->  route outlet end
 *   <!--wN-->   raw HTML binding start
 *   <!--/wN-->  raw HTML binding end
 */

import { isComponentStyleResourceMarker } from './style-markers.js';

// Marker data constants matching the handler plugin output.
export const MARKER_REPEAT_START = 'wr';
export const MARKER_COND_START = 'wc';
export const MARKER_RAW_START = 'w';
export const MARKER_RAW_END = '/w';

/** 3-bit marker collection flags for `buildSSRIndex`. */
export const MARKER_NEED_COND = 1;
export const MARKER_NEED_REPEAT = 2;
export const MARKER_NEED_RAW = 4;

const MARKER_REPEAT_ITEM = 'wi';
const MARKER_OUTLET_START = 'wo';
const EMPTY: never[] = [];

// Reusable parallel scratch stacks for iterative `buildSSRIndex` traversal.
// Only the root frame carries `rangeEnd`, so two stacks suffice; re-entrant
// calls unwind to `base` in `finally` and null out DOM references.
const ssrStackRem: number[] = [];
const ssrStackCur: Array<ChildNode | null> = [];
let ssrStackTop = 0;

export interface SSRRepeatRange {
  start: Comment;
  items: Comment[];
  end: Comment | null;
}

/** Build the paired marker data for a client-created raw binding. */
export function rawMarker(index: number, closing = false): string {
  return `${closing ? MARKER_RAW_END : MARKER_RAW_START}${index}`;
}

function isRawStartMarker(data: string): boolean {
  if (data.length < 2 || data.charCodeAt(0) !== 119 /* w */) return false;
  for (let i = 1; i < data.length; i++) {
    const code = data.charCodeAt(i);
    if (code < 48 /* 0 */ || code > 57 /* 9 */) return false;
  }
  return true;
}

function isRangeStart(data: string): boolean {
  return data === MARKER_OUTLET_START || data === MARKER_COND_START ||
    data === MARKER_REPEAT_START || isRawStartMarker(data);
}

/**
 * Collect the item markers (<!--wi-->) within a repeat range.
 *
 * Walks siblings from the repeat start marker to the repeat end marker.
 * Returns an array of <!--wi--> comment nodes that delineate items.
 */
export function collectItemMarkers(repeatStart: Comment): SSRRepeatRange {
  const items: Comment[] = [];
  return { start: repeatStart, items, end: findBlockEnd(repeatStart, MARKER_REPEAT_START, items) };
}

/**
 * Find the closing marker of a complete structural block range.
 *
 * `start` must be a `<!--wc-->`, `<!--wr-->`, `<!--wo-->`, or `<!--wN-->` comment. Walks forward with
 * depth tracking over same-type markers so nested blocks of the same kind are
 * consumed as part of the range. Returns `null` when the range is unterminated.
 */
export function findBlockEnd(start: Comment, data: string, items?: Comment[]): Comment | null {
  const endTag = `/${data}`;
  let depth = 1;
  let node: ChildNode | null = start.nextSibling;
  while (node) {
    if (node.nodeType === 8 /* COMMENT_NODE */) {
      const d = (node as Comment).data;
      if (d === data) depth++;
      else if (d === endTag && --depth === 0) return node as Comment;
      else if (items && depth === 1 && d === MARKER_REPEAT_ITEM) items.push(node as Comment);
    }
    node = node.nextSibling;
  }
  return null;
}

/**
 * Skip a complete structural block range and return the node that follows it,
 * or `null` when the range is unterminated.
 */
export function skipBlockRange(start: Comment, data: string): ChildNode | null {
  const end = findBlockEnd(start, data);
  return end ? end.nextSibling : null;
}

/**
 * Return the node `index` siblings after `first`, stopping at `end`.
 *
 * Yields `end` (or `null` past the parent's last child) when the range is
 * shorter, which is the insertion point that appends to the range.
 */
export function rangeChildAt(first: ChildNode | null, end: Node | null, index: number): Node | null {
  let node: ChildNode | null = first;
  while (index > 0 && node && node !== end) {
    node = node.nextSibling;
    index--;
  }
  return node;
}

/**
 * Number a client-created subtree the way the compiler numbered the template.
 *
 * Cloned template DOM matches `h` node for node, so a plain pre-order walk
 * reproduces the compiled indices — no server markers are involved and nothing
 * needs to be skipped.  Index `0` is the section root.
 */
export function collectTemplateElements(root: Node): Array<Node | undefined> {
  const elements: Array<Node | undefined> = [root];
  const stack: Array<ChildNode | null> = [root.firstChild];

  while (stack.length > 0) {
    const node = stack.pop();
    let child = node ?? null;
    while (child) {
      if (child.nodeType === 1 /* ELEMENT_NODE */) {
        elements.push(child);
        if (child.firstChild) {
          // Depth first: finish this element's subtree before its siblings.
          stack.push(child.nextSibling);
          child = child.firstChild;
          continue;
        }
      }
      child = child.nextSibling;
    }
  }

  return elements;
}

/**
 * A resolved view of one SSR subtree, built in a single pre-order pass.
 *
 * `elements` holds the server-rendered element for each compiled pre-order
 * index. Temporary block boundaries and repeat items are captured while
 * skipping their ranges, then reused by hydration without a second scan.
 */
export interface SSRIndex {
  /** Server-rendered elements by pre-order index; `0` is the section root. */
  elements: Array<Node | undefined>;
  /** Alternating conditional start/end markers; only unterminated ends are null. */
  conds: Array<Comment | null>;
  repeats: SSRRepeatRange[];
  raws: Array<[Comment, Comment]>;
}

function isOrdinaryElement(node: Node | null): boolean {
  return !!node && node.nodeType === 1 && !isComponentStyleResourceMarker(node as Element);
}

/**
 * Index a single wrapper and its leaf children without allocating traversal
 * frames. Non-text gaps (including outlet and style markers) use the full walk.
 */
function indexFlatWrapper(
  shape: readonly number[],
  root: Node,
  first: ChildNode | null,
  end: Node | null,
): Array<Node | undefined> | undefined {
  if ((shape[0] >> 1) !== 1 || (shape[1] >> 1) !== shape.length - 2 ||
    !first || first === end || !isOrdinaryElement(first)) return undefined;
  const elements: Array<Node | undefined> = [root, first];
  let node = first.firstChild;
  for (let i = 2; i < shape.length; i++) {
    while (node?.nodeType === 3) node = node.nextSibling;
    if (!node || !isOrdinaryElement(node)) return undefined;
    elements[i] = node;
    node = node.nextSibling;
  }
  return elements;
}

/**
 * Pair compiled static topology with its server-rendered subtree in one walk.
 *
 * The compiler records each element's direct child count and ownership bit,
 * numbers every element of a section in pre-order, and addresses
 * bindings by that number.  Walking the server output in the same order rebuilds
 * the mapping in one pass, so each binding resolves by array index.  Block
 * markers come out in document order for the same reason, which is what lets
 * the compiled `c` / `r` tables be zipped against them positionally.
 *
 * Two properties of the SSR output shape the pairing:
 *
 *  - The renderer drops inter-element whitespace that `meta.h` keeps, so text
 *    nodes do **not** line up positionally.  Only elements are paired here.
 *  - Structural blocks render as `<!--wc-->`…`<!--/wc-->` / `<!--wr-->`…
 *    `<!--/wr-->` ranges that the template does not contain, so those ranges
 *    are skipped whole - their contents belong to the block's own metadata.
 *
 * A block section is hydrated in place: `ssrRoot` is its live parent and the
 * walk covers only the siblings from `first` up to the exclusive `rangeEnd`
 * boundary.  Index `0` is still the section root, so root-level slots resolve
 * against that parent within the same bounds.
 *
 * Iterative by design - templates nest arbitrarily deep and recursion would put
 * that on the call stack.
 *
 * Cost is linear in the subtree this section owns.  Structurally nested blocks
 * are not free, though: each `<if>` / `<for>` hydrates its own body, and the
 * enclosing walk has already stepped over that body to reach its sibling, so a
 * chain of N nested blocks does O(N²) marker steps overall.  N is nesting
 * depth, not node count - at a realistic depth of 8 that is ~80 steps for the
 * whole chain - so `test-hydration-nested` in the hydration benchmark tracks it
 * rather than paying for a cross-section marker-pairing cache.
 */
export function buildSSRIndex(
  shape: readonly number[],
  ssrRoot: Node,
  needMarkers: number,
  first: ChildNode | null = ssrRoot.firstChild,
  rangeEnd: Node | null = null,
): SSRIndex {
  if (!needMarkers) {
    const flat = shape.length === 1 ? [ssrRoot] : indexFlatWrapper(shape, ssrRoot, first, rangeEnd);
    if (flat) return { elements: flat, conds: EMPTY, repeats: EMPTY, raws: EMPTY };
  }
  const elements: Array<Node | undefined> = [ssrRoot];
  const conds: Array<Comment | null> = needMarkers & MARKER_NEED_COND ? [] : EMPTY;
  const repeats: SSRRepeatRange[] = needMarkers & MARKER_NEED_REPEAT ? [] : EMPTY;
  const raws: Array<[Comment, Comment]> = needMarkers & MARKER_NEED_RAW ? [] : EMPTY;
  // Only the root frame is bounded.  A block range shares its parent with the
  // following item or block, so an unbounded frame would run past the range's
  // closing marker once the template ran out and adopt a following sibling
  // block's marker as its own.
  const base = ssrStackTop;
  ssrStackRem[ssrStackTop] = shape[0] >> 1;
  ssrStackCur[ssrStackTop++] = first;
  let index = 0;

  try {
    while (ssrStackTop > base) {
      const frame = ssrStackTop - 1;
      const frameEnd = frame === base ? rangeEnd : null;

      // Advance the SSR cursor to the next element, recording block markers in
      // document order and stepping over their ranges.
      let s = ssrStackCur[frame];
      let outletEnd: Comment | null = null;
      while (s && s !== frameEnd) {
        const type = s.nodeType;
        if (type === 8 /* COMMENT_NODE */) {
          const data = (s as Comment).data;
          if (isRangeStart(data)) {
            const isRepeat = data === MARKER_REPEAT_START;
            const items = isRepeat && (needMarkers & MARKER_NEED_REPEAT) ? [] : undefined;
            const end = findBlockEnd(s as Comment, data, items);
            if (data === MARKER_OUTLET_START) {
              outletEnd = end;
              if (!end) s = null;
              break;
            }
            if (isRepeat) {
              if (items) repeats.push({ start: s as Comment, items, end });
            } else if (data === MARKER_COND_START) {
              if (needMarkers & MARKER_NEED_COND) conds.push(s as Comment, end);
            } else if (end && (needMarkers & MARKER_NEED_RAW)) {
              raws.push([s as Comment, end]);
            }
            s = end ? end.nextSibling : null;
            continue;
          }
        } else if (type === 1 /* ELEMENT_NODE */) {
          // A compiler-emitted style fallback is server-only: `meta.h` never
          // contains it, so counting it would pair every following template
          // element with its predecessor's node. `findByOrdinal` skips it for
          // the same reason.
          if (!isComponentStyleResourceMarker(s as Element)) break;
        }
        s = s.nextSibling;
      }
      if (s === frameEnd) s = null;

      if (ssrStackRem[frame] === 0) {
        ssrStackCur[frame] = null;
        ssrStackTop = frame;
        continue;
      }

      // The counter follows the template, never the server output, so a run of
      // missing SSR elements leaves holes rather than shifting every index after
      // it onto the wrong node.
      index++;
      if (outletEnd) {
        // One compiled <outlet> slot, but no live element belongs to this template.
        // Skip the child routes, which hydrate independently.
        ssrStackCur[frame] = outletEnd.nextSibling;
        s = null;
      } else if (s) {
        elements[index] = s;
        ssrStackCur[frame] = s.nextSibling;
      }
      ssrStackRem[frame]--;

      // Descend where the static topology owns children. An empty element can
      // still hold block markers -
      // `<ul><for ...></ul>` compiles to an empty `<ul>` - so it is worth walking
      // too, but only when this section actually has blocks to place.  A custom
      // element is the exception either way: with no template children it
      // contributes no projected content, and whatever the server rendered inside
      // belongs to that component, not to this one.
      const childShape = shape[index];
      const childCount = childShape >> 1;
      if (childCount > 0 || (needMarkers && (childShape & 1) && s?.firstChild)) {
        ssrStackRem[ssrStackTop] = childCount;
        ssrStackCur[ssrStackTop++] = s ? s.firstChild : null;
      }
    }
  } finally {
    while (ssrStackTop > base) ssrStackCur[--ssrStackTop] = null;
  }

  return { elements, conds, repeats, raws };
}


/**
 * Find the Nth child of a given nodeType, skipping structural block ranges.
 *
 * The compiled template static HTML (`meta.h`) does not contain conditional
 * or repeat block content — those are stored as separate block metadata.
 * But the SSR DOM has this content rendered inline between marker pairs
 * (`<!--wc-->...<!--/wc-->` and `<!--wr-->...<!--/wr-->`).
 *
 * This function walks `parent.firstChild` → siblings, counting only
 * children of the requested `nodeType` that are NOT inside a structural
 * block range or compiler-emitted style fallback. Nested blocks of the same
 * type are handled via depth tracking. Returns the child at the given
 * `ordinal`, or null.
 *
 * Used by static slot fallback to keep SSR nodes aligned with the template.
 * Element bindings resolve directly from the stable pre-order element table
 * built by `buildSSRIndex`. Text bindings cannot use that table because SSR
 * strips formatting-whitespace text nodes that remain in `meta.h`; their
 * fallback boundaries are therefore located by node type and ordinal.
 *
 * **Requires closing markers to still be in the DOM** - caller must retain
 * `<!--/wc-->`, `<!--/wr-->`, and paired raw-range end markers until all
 * resolution is done.
 *
 * A block range passes its first node and exclusive `end` boundary so ordinals
 * count only that range rather than every child of the shared parent.
 */
export function findByOrdinal(
  parent: Node,
  nodeType: number,
  ordinal: number,
  first: ChildNode | null = parent.firstChild,
  end: Node | null = null,
): Node | null {
  let count = 0;
  let child = first;
  while (child && child !== end) {
    // Detect a structural block opening marker and skip the entire range.
    if (child.nodeType === 8 /* COMMENT_NODE */) {
      const data = (child as Comment).data;
      if (isRangeStart(data)) {
        // A text binding before an outlet inserts before its range, not a route.
        if (data === MARKER_OUTLET_START && nodeType === 1 && count++ === ordinal) return child;
        child = skipBlockRange(child as Comment, data);
        continue;
      }
    }
    const isStyleResource = child.nodeType === 1 &&
      isComponentStyleResourceMarker(child as Element);
    if (child.nodeType === nodeType && !isStyleResource) {
      if (count === ordinal) return child;
      count++;
    }
    child = child.nextSibling;
  }
  return null;
}
