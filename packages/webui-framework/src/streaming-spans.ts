// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { PendingBoundaryUpdates, SpanBypass } from './streaming-deferred.js';
import {
  isPlainObject,
  MAX_BOUNDARY_OCCURRENCES,
  MAX_MARKER_SCAN_NODES,
  safeRemove,
  safeRemoveAttribute,
  SPAN_START_PREFIX,
  STREAMING_SPAN_HOST_ATTR,
} from './streaming-dom.js';
import type { HydrationRange } from './streaming-dom.js';
import { streamingHooks } from './streaming-hooks.js';

/** Maximum runtime component ancestry crossed by one early boundary. */
export const MAX_SPAN_NESTING = 32;

const INVALID_SPAN_ID = -1;
const NOT_A_SPAN_HOST = -2;

type OpenSpan = [
  host: Element,
  start: Comment | null,
  parentId: number | undefined,
  openChildren: number,
  pending?: number,
  state?: Record<string, unknown>,
  updates?: PendingBoundaryUpdates,
];

const openSpans = new Map<number, OpenSpan>();
const scratch: Array<[Element, number]> = [];
let nextExpectedSpanInstanceId = 0;

function spanIdOf(element: Element): number {
  const raw = element.getAttribute?.(STREAMING_SPAN_HOST_ATTR);
  if (raw == null) return NOT_A_SPAN_HOST;
  const value = Number(raw);
  return (value >>> 0) === value && String(value) === raw
    ? value
    : INVALID_SPAN_ID;
}

function registerEnclosingSpans(
  renderRoot: Node,
  enclosingSpanInstanceId: number,
): SpanBypass | string | undefined {
  try {
    let current: Node | null = renderRoot;
    let hops = 0;

    while (current && hops++ < MAX_MARKER_SCAN_NODES) {
      const t: number = current.nodeType;
      if (t === 1) {
        const id = spanIdOf(current as Element);
        if (id !== NOT_A_SPAN_HOST) {
          if (scratch.length >= MAX_SPAN_NESTING) return `span depth > ${MAX_SPAN_NESTING}`;
          if (id === INVALID_SPAN_ID) return `bad ${STREAMING_SPAN_HOST_ATTR}`;
          if (!scratch.length && id !== enclosingSpanInstanceId) return `span ${enclosingSpanInstanceId} != ${id}`;
          scratch.push([current as Element, id]);
        }
      }
      current = t === 11
        ? (current as ShadowRoot).host
        : (current as Element).assignedSlot || current.parentNode;
    }

    if (!scratch.length) return `no span ${enclosingSpanInstanceId}`;
    if (current) return `span walk > ${MAX_MARKER_SCAN_NODES}`;

    for (let i = scratch.length - 1; i >= 0; i--) {
      const [host, id] = scratch[i];
      const parentId = scratch[i + 1]?.[1];
      const existing = openSpans.get(id);
      if (existing) {
        if (existing[0] !== host || (existing[1] && existing[2] !== parentId)) return `bad span ${id}`;
        continue;
      }
      if (id !== nextExpectedSpanInstanceId) return `span ${id} != ${nextExpectedSpanInstanceId}`;
      const marker = host.previousSibling;
      if (marker?.nodeType !== 8 || (marker as Comment).data !== `${SPAN_START_PREFIX}${id}`) {
        return `no start ${id}`;
      }
      const parent = openSpans.get(parentId!);
      if (parentId !== undefined && !parent) return `closed parent ${parentId}`;
      openSpans.set(id, [host, marker as Comment, parentId, 0]);
      if (parent) parent[3]++;
      nextExpectedSpanInstanceId++;
    }
    return [String(enclosingSpanInstanceId), scratch[0][0]];
  } finally {
    scratch.length = 0;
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
function prepareSpanCompletion(
  id: number,
  range: HydrationRange,
  pendingDeferred?: number,
): string | undefined {
  if (
    pendingDeferred !== undefined &&
    ((pendingDeferred >>> 0) !== pendingDeferred || !pendingDeferred || pendingDeferred > MAX_BOUNDARY_OCCURRENCES)
  ) {
    return `bad span ${id}`;
  }
  const [start, end] = range;

  let host: Element | undefined;
  for (let hops = 0, node = start.nextSibling; node && node !== end; node = node.nextSibling) {
    if (hops++ >= MAX_MARKER_SCAN_NODES) return `span ${id} > ${MAX_MARKER_SCAN_NODES}`;
    if (node.nodeType === 1) {
      const hostId = spanIdOf(node as Element);
      if (hostId === INVALID_SPAN_ID) return `bad ${STREAMING_SPAN_HOST_ATTR}`;
      if (hostId !== NOT_A_SPAN_HOST) {
        if (hostId !== id) return `span ${id} != ${hostId}`;
        host = node as Element;
        break;
      }
    }
  }
  if (!host) return `no host ${id}`;

  let span = openSpans.get(id);
  if (!span) {
    const res = registerEnclosingSpans(host, id);
    if (typeof res === 'string') return res;
    span = openSpans.get(id)!;
  }
  if (span[3]) return `open child ${id}`;
  if (span[0] !== host || span[1] !== start || host.parentNode !== start.parentNode) {
    return `bad span ${id}`;
  }
}

const canon = (v: unknown): string =>
  JSON.stringify(v, (_, x) => {
    if (!isPlainObject(x)) return x;
    const o = Object.create(null) as Record<string, unknown>;
    for (const k of Object.keys(x).sort()) o[k] = x[k];
    return o;
  });

/**
 * Release a completed span, park it if direct deferred boundaries remain,
 * or resolve one deferred child boundary (`pendingDeferred === 0`) and return
 * the unparked host tuple once the final deferred slot commits.
 */
function completeSpan(
  id: number | undefined,
  pendingDeferred?: number,
  state?: Record<string, unknown>,
  updates?: PendingBoundaryUpdates,
): readonly [
  host: Element,
  state: Record<string, unknown> | undefined,
  updates?: PendingBoundaryUpdates,
] | undefined {
  const span = openSpans.get(id!);
  if (!span) return;
  if (pendingDeferred === 0) {
    if (span[1]) return;
    if (state) {
      const patch = span[6]?.[4];
      if (patch) {
        for (const k of Object.keys(patch)) {
          const next = canon(state[k]);
          if (next && next !== canon(span[5]?.[k])) delete patch[k];
        }
      }
      span[5] = { ...span[5], ...state };
    }
    if (updates) updates[5] = span[6] ??= [[], true, -1, 1];
    if (--span[4]!) return;
  } else {
    const parent = openSpans.get(span[2]!);
    if (parent?.[3]) parent[3]--;
    if (pendingDeferred) {
      span[1] = null;
      span[4] = pendingDeferred;
      span[5] = state;
      return;
    }
  }
  openSpans.delete(id!);
  safeRemoveAttribute(span[0], STREAMING_SPAN_HOST_ATTR);
  if (!span[1]) return [span[0], span[5], span[6]];
}

function abandonOpenSpans(): void {
  for (const span of openSpans.values()) {
    safeRemoveAttribute(span[0], STREAMING_SPAN_HOST_ATTR);
    safeRemove(span[1]);
  }
  openSpans.clear();
  nextExpectedSpanInstanceId = 0;
}

/**
 * Opt-in installer for component-local streaming spans (`<!--ws:S-->`).
 *
 * Pass to `startStreaming({ spans: streamingSpans })` when `<boundary>`
 * declarations live inside reusable component templates.
 */
export function streamingSpans(): void {
  streamingHooks.p = [
    registerEnclosingSpans,
    prepareSpanCompletion,
    completeSpan,
    abandonOpenSpans,
    () => openSpans.size,
    (el) => openSpans.get(spanIdOf(el))?.[1] === null,
  ];
}
