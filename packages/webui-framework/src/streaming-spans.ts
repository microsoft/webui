// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  MAX_MARKER_SCAN_NODES,
  safeRemove,
  safeRemoveAttribute,
  SPAN_START_PREFIX,
  STREAMING_SPAN_HOST_ATTR,
} from './streaming-dom.js';
import type { HydrationRange } from './streaming-dom.js';

/** Maximum runtime component ancestry crossed by one early boundary. */
export const MAX_SPAN_NESTING = 32;

const INVALID_SPAN_ID = -1;
const NOT_A_SPAN_HOST = -2;

interface OpenSpan {
  readonly host: Element;
  readonly start: Comment;
  readonly parentId: number | undefined;
  openChildren: number;
}

/**
 * Unfinished component hosts, keyed by SpanInstanceId.
 *
 * This is the *current* ancestor chain, not a growing pool: a span is only ever
 * registered as part of one boundary's spanning ancestry, and the server opens
 * and closes spans as a strict stack, so an entry is dropped by `completeSpan`
 * before any span outside that chain can register. `MAX_SPAN_NESTING` bounds
 * the chain — and therefore this map — on the one walk that fills it.
 */
const openSpans = new Map<number, OpenSpan>();
// Reused by the single-record pump while it validates one ancestor chain.
const hostScratch: Element[] = [];
const idScratch: number[] = [];
let nextExpectedSpanInstanceId = 0;

/**
 * Read one element's declared SpanInstanceId.
 *
 * `NOT_A_SPAN_HOST` when the element carries no marker at all and
 * `INVALID_SPAN_ID` when it carries one that is not a canonical base-10
 * integer, so both discovery walks share one attribute read and one parse.
 */
function spanIdOf(element: Element): number {
  const raw = typeof element.getAttribute === 'function'
    ? element.getAttribute(STREAMING_SPAN_HOST_ATTR)
    : null;
  if (raw === null) return NOT_A_SPAN_HOST;
  const value = Number(raw);
  return raw.length > 0 && Number.isSafeInteger(value) && value >= 0 && String(value) === raw
    ? value
    : INVALID_SPAN_ID;
}

/**
 * The element one already-registered span will eventually activate.
 *
 * The coordinator hands this to the activation walk so an entitled early root
 * can skip that exact ancestor by identity — no attribute name, and no span
 * bookkeeping, ever reaches the always-shipped bundle.
 */
export function spanHostFor(id: number): Element | undefined {
  return openSpans.get(id)?.host;
}

/**
 * Register the unfinished component ancestry enclosing an early boundary.
 *
 * Span IDs are allocated where `<!--ws:S-->` starts, outer-first and gapless.
 * Walking from the boundary render root discovers them inner-first, so the two
 * module-level scratch arrays are replayed backwards without per-record maps.
 */
export function registerEnclosingSpans(
  renderRoot: Node,
  enclosingSpanInstanceId: number,
): string | null {
  hostScratch.length = idScratch.length = 0;
  try {
    let current: Node | null = renderRoot;
    let hops = 0;
    let firstSpan = true;

    while (current && hops < MAX_MARKER_SCAN_NODES) {
      hops++;
      const id = current.nodeType === 1 ? spanIdOf(current as Element) : NOT_A_SPAN_HOST;
      if (id !== NOT_A_SPAN_HOST) {
        if (hostScratch.length >= MAX_SPAN_NESTING) return `span nesting exceeds ${MAX_SPAN_NESTING}`;
        if (id === INVALID_SPAN_ID) return `invalid ${STREAMING_SPAN_HOST_ATTR}`;
        if (firstSpan && id !== enclosingSpanInstanceId) {
          return `enclosing span ${enclosingSpanInstanceId} mismatch (${id})`;
        }
        firstSpan = false;
        hostScratch.push(current as Element);
        idScratch.push(id);
      }
      current = current.nodeType === 11
        ? (current as ShadowRoot).host ?? null
        : (current.nodeType === 1 && (current as Element).assignedSlot) || current.parentNode;
    }

    if (firstSpan) return `missing enclosing span ${enclosingSpanInstanceId}`;
    if (current) return `span ancestor walk exceeds ${MAX_MARKER_SCAN_NODES}`;

    for (let i = hostScratch.length - 1; i >= 0; i--) {
      const id = idScratch[i];
      const host = hostScratch[i];
      const parentId = i + 1 < idScratch.length ? idScratch[i + 1] : undefined;
      const existing = openSpans.get(id);
      if (existing) {
        if (existing.host !== host || existing.parentId !== parentId) {
          return `span ${id} ancestry mismatch`;
        }
        continue;
      }
      if (id !== nextExpectedSpanInstanceId) {
        return `expected span ${nextExpectedSpanInstanceId}, got ${id}`;
      }
      const marker = host.previousSibling;
      if (marker?.nodeType !== 8 || (marker as Comment).data !== `${SPAN_START_PREFIX}${id}`) {
        return `missing start marker for span ${id}`;
      }
      const parent = parentId === undefined ? undefined : openSpans.get(parentId);
      if (parentId !== undefined && !parent) return `parent span ${parentId} not open`;
      openSpans.set(id, { host, start: marker as Comment, parentId, openChildren: 0 });
      if (parent) parent.openChildren++;
      nextExpectedSpanInstanceId++;
    }
    return null;
  } finally {
    hostScratch.length = idScratch.length = 0;
  }
}

/**
 * Resolve and validate one span completion before it mutates or hydrates.
 *
 * One bounded, root-local sibling scan serves both jobs. A span opened by an
 * earlier checkpoint is already registered and only needs its recorded host and
 * marker confirmed; a zero-occurrence span has never been seen at all, so the
 * same scan discovers the host its ancestry is registered from.
 */
export function prepareSpanCompletion(
  id: number,
  range: HydrationRange,
): string | null {
  const { start, end } = range;
  if (!start || !end) return `span ${id} completion is markerless`;

  let host: Element | undefined;
  let node = start.nextSibling;
  for (let hops = 0; node && node !== end; hops++) {
    if (hops >= MAX_MARKER_SCAN_NODES) return `span ${id} scan exceeds ${MAX_MARKER_SCAN_NODES}`;
    if (node.nodeType === 1) {
      const hostId = spanIdOf(node as Element);
      if (hostId === INVALID_SPAN_ID) return `invalid ${STREAMING_SPAN_HOST_ATTR}`;
      if (hostId !== NOT_A_SPAN_HOST) {
        if (hostId !== id) return `span ${id} host mismatch (${hostId})`;
        host = node as Element;
        break;
      }
    }
    node = node.nextSibling;
  }
  if (!host) return `missing host for span ${id}`;

  let span = openSpans.get(id);
  if (!span) {
    const error = registerEnclosingSpans(host, id);
    if (error) return error;
    span = openSpans.get(id);
  }
  if (!span) return `span ${id} is not open`;
  if (span.openChildren !== 0) return `span ${id} has open children`;
  return span.host === host && span.start === start && host.parentNode === start.parentNode
    ? null
    : `mismatched markers for span ${id}`;
}

/** Release one successfully completed span and its ancestry accounting. */
export function completeSpan(id: number): void {
  const span = openSpans.get(id);
  if (!span) return;
  openSpans.delete(id);
  safeRemoveAttribute(span.host, STREAMING_SPAN_HOST_ATTR);
  if (span.parentId === undefined) return;
  const parent = openSpans.get(span.parentId);
  if (parent && parent.openChildren > 0) parent.openChildren--;
}

/** Fail-closed release of every retained span host and opening marker. */
export function abandonOpenSpans(): void {
  for (const span of openSpans.values()) {
    safeRemoveAttribute(span.host, STREAMING_SPAN_HOST_ATTR);
    safeRemove(span.start);
  }
  openSpans.clear();
  hostScratch.length = idScratch.length = 0;
  nextExpectedSpanInstanceId = 0;
}

export function openSpanCountForTests(): number {
  return openSpans.size;
}

/** Whether terminal validation still has unfinished component spans. */
export function hasOpenSpans(): boolean {
  return openSpans.size !== 0;
}
