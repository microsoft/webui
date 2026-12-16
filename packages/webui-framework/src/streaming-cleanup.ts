// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  BOUNDARY_SCRIPT_ATTR,
  BOUNDARY_START_PREFIX,
  firstNodeWithin,
  MAX_MARKER_SCAN_NODES,
  nextAfterSubtreeWithin,
  nextWithinRoot,
  safeRemoveAttribute,
  safeRemove,
  SPAN_START_PREFIX,
  STREAMING_ENCLOSING_SPAN_ATTR,
  STREAMING_SPAN_HOST_ATTR,
  streamingErrorMessage,
} from './streaming-dom.js';
import { STREAMED_HOST_ATTR } from './streaming-mode.js';
import type { HydrationBridge, HydrationEvent } from './hydration-completion-contract.js';

const STREAMING_BOUNDARY_ABANDON = Symbol.for(
  'microsoft.webui.boundaryAbandon',
);

/**
 * Every compiler-owned attribute one streamed root can still be carrying.
 *
 * Listed once so the abandon check and the post-activation strip cannot drift
 * apart, and so a future marker costs one array entry instead of two more
 * call sites.
 */
const STREAMING_ROOT_ATTRS = [
  STREAMED_HOST_ATTR,
  STREAMING_SPAN_HOST_ATTR,
  STREAMING_ENCLOSING_SPAN_ATTR,
] as const;

type BoundaryAbandonable = Element & {
  [STREAMING_BOUNDARY_ABANDON]?: () => void;
};

/** Clear both coordinator and element-owned streaming state from one root. */
export function abandonDeferredElement(el: Element): void {
  if (!STREAMING_ROOT_ATTRS.some((attr) => el.hasAttribute(attr))) return;
  try {
    const hook = (el as BoundaryAbandonable)[STREAMING_BOUNDARY_ABANDON];
    if (typeof hook === 'function') hook.call(el);
  } catch (error) {
    console.error(
      `[WebUI] streaming: abandon failed for <${el.localName ?? '?'}>: ${streamingErrorMessage(error)}`,
    );
  } finally {
    removeStreamingAttributes(el, 0 satisfies HydrationEvent);
  }
}

/** Strip every compiler-owned streaming marker from one finished root. */
export function removeStreamingAttributes(el: Element, event?: HydrationEvent): void {
  for (const attr of STREAMING_ROOT_ATTRS) safeRemoveAttribute(el, attr);
  if (event !== undefined && typeof window < 'u') {
    (window.__webui as HydrationBridge | undefined)?._hc?.(el, event);
  }
}

/** Release a retained subtree after its undefined outer fails activation. */
export function abandonDeferredDescendants(root: Element): void {
  abandonWalk(firstNodeWithin(root), root, null, false);
}

/** Strip streamed state from one marker-delimited range. */
export function abandonDeferredRange(
  startMarker: Comment,
  endMarker: Node,
): void {
  if (startMarker.parentNode) {
    abandonWalk(startMarker.nextSibling, startMarker.parentNode, endMarker, false);
  }
}

/** Bounded failure-only sweep for roots preceding a missing sentinel. */
export function abandonDeferredDocumentRoots(): void {
  if (typeof document === 'undefined') return;
  const docRoot = document.documentElement;
  if (docRoot) {
    abandonWalk(docRoot.firstChild, docRoot, null, true);
    abandonDeferredElement(docRoot);
  } else if (typeof document.getElementsByTagName === 'function') {
    const elements = document.getElementsByTagName('*');
    for (let i = 0, limit = Math.min(elements.length, MAX_MARKER_SCAN_NODES); i < limit; i++) {
      const el = elements[i];
      abandonDeferredElement(el);
      if (el.shadowRoot) abandonWalk(el.shadowRoot.firstChild, el.shadowRoot, null, true);
    }
  }
}

/** Strip streamed roots (and optionally generated scaffolding/markers) from one tree. */
function abandonWalk(
  first: Node | null,
  root: Node,
  end: Node | null,
  stripScaffold: boolean,
): void {
  let node = first;
  for (let visited = 0; node && node !== end && visited < MAX_MARKER_SCAN_NODES; visited++) {
    let next: Node | null;
    if (node.nodeType === 1) {
      const el = node as Element;
      const scaffold = stripScaffold && (el.tagName === 'WEBUI-HYDRATE' || el.hasAttribute(BOUNDARY_SCRIPT_ATTR));
      next = scaffold ? nextAfterSubtreeWithin(node, root) : nextWithinRoot(node, root);
      if (scaffold) safeRemove(el);
      else abandonDeferredElement(el);
    } else {
      next = nextWithinRoot(node, root);
      if (stripScaffold && node.nodeType === 8) {
        const data = (node as Comment).data;
        const d = data[0] === '/' ? data.slice(1) : data;
        if (d.startsWith(BOUNDARY_START_PREFIX) || d.startsWith(SPAN_START_PREFIX)) safeRemove(node);
      }
    }
    node = next;
  }
}
