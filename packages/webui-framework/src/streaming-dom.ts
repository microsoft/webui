// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

export const BOUNDARY_SCRIPT_ATTR = 'data-webui-boundary';
export const MAX_ELEMENTS_PER_BOUNDARY = 10_000;
export const MAX_MARKER_SCAN_NODES = 50_000;
export const MAX_BOUNDARY_SCRIPT_SCAN = 8;

/**
 * Compiler-owned SpanInstanceId on an unfinished component host.
 *
 * The value is a canonical base-10 integer. It identifies the root-local
 * `<!--ws:S-->...<!--/ws:S-->` range that will eventually activate this host.
 *
 * It lives here, in the opt-in streaming graph, rather than in
 * `streaming-mode.ts`: only the coordinator ever reads or writes it, so the
 * always-shipped bundle must not carry the name.
 */
export const STREAMING_SPAN_HOST_ATTR = 'data-ws-span';
/**
 * Compiler-owned enclosing SpanInstanceId on an early boundary child root.
 *
 * Matching this value to `data-ws-span` lets that root bypass exactly one
 * unfinished ancestor barrier. Unmarked or mismatched roots stay dormant. The
 * coordinator resolves the match and hands `TemplateElement` the concrete
 * ancestor element, so nothing outside this graph parses the value.
 */
export const STREAMING_ENCLOSING_SPAN_ATTR = 'data-ws-enclosing';

/** Normalize an unknown exception for cold streaming diagnostics. */
export function streamingErrorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Root-local runtime BoundaryInstanceId marker prefixes. */
export const BOUNDARY_START_PREFIX = 'wb:';
export const BOUNDARY_END_PREFIX = '/wb:';
/** Root-local runtime SpanInstanceId marker prefixes. */
export const SPAN_START_PREFIX = 'ws:';
export const SPAN_END_PREFIX = '/ws:';

/**
 * Whether one comment closes a boundary or span range.
 *
 * Every end marker is its start marker prefixed with `/`, which is also what
 * lets `findRangeStartMarkerByPrefix` pair the two with a single slice.
 */
export function isRangeEndMarker(data: string): boolean {
  return data.startsWith(BOUNDARY_END_PREFIX) ||
    data.startsWith(SPAN_END_PREFIX);
}

/** The DOM span one committed boundary activates. */
export interface HydrationRange {
  readonly start: Comment | null;
  readonly end: Comment | null;
}

export type RangeResolution =
  | { readonly ok: true; readonly range: HydrationRange }
  | { readonly ok: false; readonly reason: string; readonly truncated: false }
  | {
      readonly ok: false;
      readonly reason: string;
      readonly truncated: true;
      readonly start: Comment | null;
    };

/** Resolve the root-local marker range for one boundary or span occurrence. */
export function resolveMarkerRange(
  scriptEl: Element,
  instanceId: number,
  isSpan: boolean,
): RangeResolution {
  const startPrefix = isSpan ? SPAN_START_PREFIX : BOUNDARY_START_PREFIX;
  const endPrefix = isSpan ? SPAN_END_PREFIX : BOUNDARY_END_PREFIX;
  const kind = isSpan ? 'span' : 'boundary';
  const prev = previousComment(scriptEl);
  const end = prev?.data === `${endPrefix}${instanceId}` ? prev : null;
  if (end) {
    const start = findCommentBefore(end, `${startPrefix}${instanceId}`);
    return start
      ? { ok: true, range: { start, end } }
      : { ok: false, reason: `missing ${kind} ${instanceId} start`, truncated: false };
  }
  return {
    ok: false,
    reason: `missing ${kind} ${instanceId} end`,
    truncated: true,
    start: findCommentBefore(scriptEl, `${startPrefix}${instanceId}`),
  };
}

export function findBoundaryScript(sentinel: Element): Element | null {
  let node = sentinel.previousElementSibling;
  for (let hops = 0; node && hops < MAX_BOUNDARY_SCRIPT_SCAN; hops++) {
    if (node.tagName === 'SCRIPT' && node.hasAttribute(BOUNDARY_SCRIPT_ATTR)) return node;
    node = node.previousElementSibling;
  }
  return null;
}

/** Find a rejected record's end marker without a valid parsed target. */
export function findRangeEndMarkerByPrefix(scriptEl: Element): Comment | null {
  const marker = previousComment(scriptEl);
  return marker && isRangeEndMarker(marker.data) ? marker : null;
}

/**
 * Find the start marker paired with a structurally discovered end marker.
 *
 * `/wb:7` pairs with `wb:7` and `/ws:7` with `ws:7`, so dropping the leading
 * `/` is the pairing for both range kinds.
 */
export function findRangeStartMarkerByPrefix(endMarker: Comment): Comment | null {
  return findCommentBefore(endMarker, endMarker.data.slice(1));
}

function previousComment(node: Node): Comment | null {
  const previous = node.previousSibling;
  return previous?.nodeType === 8 /* COMMENT_NODE */
    ? (previous as Comment)
    : null;
}

function findCommentBefore(nodeBefore: Node, target: string): Comment | null {
  let node: Node | null = nodeBefore.previousSibling;
  for (let hops = 0; node && hops < MAX_MARKER_SCAN_NODES; hops++) {
    if (
      node.nodeType === 8 /* COMMENT_NODE */ &&
      (node as Comment).data === target
    ) {
      return node as Comment;
    }
    node = node.previousSibling;
  }
  return null;
}

/** Remove a node without letting a detached or hostile node throw. */
export function safeRemove(node: Node | null | undefined): void {
  try {
    (node as ChildNode | null | undefined)?.remove?.();
  } catch {
    // Already detached or non-removable.
  }
}

/** Remove an attribute without letting an exotic element throw. */
export function safeRemoveAttribute(el: Element, name: string): void {
  try {
    el.removeAttribute?.(name);
  } catch {
    // Non-removable attribute host.
  }
}

/** Remove generated payload, sentinel, extension scripts, and markers. */
export function removeBoundaryScaffolding(
  sentinel: Element,
  scriptEl: Element | null,
  startMarker: Comment | null,
  endMarker: Comment | null,
): void {
  let node: Element | null = scriptEl ? sentinel.previousElementSibling : null;
  safeRemove(sentinel);
  for (let hops = 0; node && hops <= MAX_BOUNDARY_SCRIPT_SCAN; hops++) {
    const previous = node.previousElementSibling;
    const done = node === scriptEl;
    safeRemove(node);
    if (done) break;
    node = previous;
  }
  safeRemove(endMarker);
  safeRemove(startMarker);
}

/** First node in an element's boundary-order subtree. */
export function firstNodeWithin(root: Element): Node | null {
  return root.shadowRoot?.firstChild ?? root.firstChild;
}

/** Continue boundary-order traversal without leaving `root`. */
export function nextWithinRoot(node: Node, root: Node): Node | null {
  if (node.nodeType === 1 /* ELEMENT_NODE */) {
    const shadowRoot = (node as Element).shadowRoot;
    if (shadowRoot?.firstChild) return shadowRoot.firstChild;
  }
  if (node.firstChild) return node.firstChild;
  return nextAfterSubtreeWithin(node, root);
}

/** Return the node after `node`'s subtree without leaving `root`. */
export function nextAfterSubtreeWithin(
  node: Node,
  root: Node,
): Node | null {
  let current: Node | null = node;
  while (current && current !== root) {
    if (current.nodeType === 11 /* DOCUMENT_FRAGMENT_NODE */) {
      const host: Element | null = (current as ShadowRoot).host ?? null;
      if (host) {
        if (host.firstChild) return host.firstChild;
        current = host;
        continue;
      }
    }
    if (current.nextSibling) return current.nextSibling;
    current = current.parentNode;
  }
  return null;
}
