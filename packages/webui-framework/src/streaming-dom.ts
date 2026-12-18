// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

export const BOUNDARY_SCRIPT_ATTR = 'data-webui-boundary';
export const MAX_BOUNDARY_OCCURRENCES = 512;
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

/** Narrow a parsed JSON value to a non-null, non-array object. */
export function isPlainObject(value: unknown): value is Record<string, unknown> {
  return !!value && typeof value === 'object' && !Array.isArray(value);
}

/** Throw a plain Error; shared cold helper across streaming modules. */
export function throwStreamingError(message: string): never {
  throw new Error(message);
}

/** Normalize an unknown exception for cold streaming diagnostics. */
export function streamingErrorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** Lowercase tag name helper for cold streaming diagnostics and tag lookups. */
export function tagOf(el: Element): string {
  return el.tagName.toLowerCase();
}

/** Root-local runtime BoundaryInstanceId and SpanInstanceId marker prefixes. */
export const BOUNDARY_START_PREFIX = 'wb:';
export const SPAN_START_PREFIX = 'ws:';

/** The DOM span one committed boundary activates: `[start, end]`. */
export type HydrationRange = readonly [start: Comment, end: Comment];

export type RangeResolution =
  | HydrationRange
  | readonly [reason: string, truncatedStart: Comment | null | false];

/** Resolve the root-local marker range for one boundary or span occurrence. */
export function resolveMarkerRange(
  scriptEl: Element,
  instanceId: number,
  isSpan: boolean,
): RangeResolution {
  const tag = `${isSpan ? SPAN_START_PREFIX : BOUNDARY_START_PREFIX}${instanceId}`;
  const prev = scriptEl.previousSibling;
  const end = prev?.nodeType === 8 && (prev as Comment).data === `/${tag}` ? (prev as Comment) : null;
  const start = findCommentBefore(end ?? scriptEl, tag);
  if (end && start) return [start, end];
  return [`missing ${isSpan ? 'span' : 'boundary'} ${instanceId} ${end ? 'start' : 'end'}`, end ? false : start];
}

export function findBoundaryScript(sentinel: Element): Element | null {
  for (
    let hops = 0, node = sentinel.previousElementSibling;
    node && hops < MAX_BOUNDARY_SCRIPT_SCAN;
    hops++, node = node.previousElementSibling
  ) {
    if (node.tagName === 'SCRIPT' && node.hasAttribute(BOUNDARY_SCRIPT_ATTR)) return node;
  }
  return null;
}

/** Find a rejected record's end marker without a valid parsed target. */
export function findRangeEndMarkerByPrefix(scriptEl: Element): Comment | null {
  const prev = scriptEl.previousSibling;
  const data = prev?.nodeType === 8 ? (prev as Comment).data : '';
  return data.startsWith('/wb:') || data.startsWith('/ws:') ? (prev as Comment) : null;
}

export function findCommentBefore(nodeBefore: Node, target: string): Comment | null {
  for (
    let hops = 0, node = nodeBefore.previousSibling;
    node && hops < MAX_MARKER_SCAN_NODES;
    hops++, node = node.previousSibling
  ) {
    if (node.nodeType === 8 && (node as Comment).data === target) return node as Comment;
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
  startMarker?: Comment | null,
  endMarker?: Comment | null,
): void {
  let node: Element | null = scriptEl ? sentinel.previousElementSibling : null;
  safeRemove(sentinel);
  for (let hops = 0; node && hops <= MAX_BOUNDARY_SCRIPT_SCAN; hops++) {
    const previous = node.previousElementSibling;
    safeRemove(node);
    if (node === scriptEl) break;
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
  return (node.nodeType === 1 && (node as Element).shadowRoot?.firstChild)
    || node.firstChild
    || nextAfterSubtreeWithin(node, root);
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
