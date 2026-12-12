// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Document-scoped FIFO coordinator for progressive hydration checkpoints.
 *
 * Protocol decoding, DOM placement, bootstrap merging, and deferred-root
 * activation live in focused sibling modules. This file owns only stream
 * ordering, failure policy, lifecycle accounting, and terminal validation.
 */

import {
  abortStreamingGate,
  markBoundaryCommitted,
  markBoundaryPending,
} from './lifecycle.js';
import {
  activateRootsBetween,
} from './streaming-activation.js';
import { applyBoundaryBootstrap } from './streaming-bootstrap.js';
import {
  abandonDeferredDocumentRoots,
  abandonDeferredRange,
} from './streaming-cleanup.js';
import {
  abandonPendingWaiters,
  configureStreamingFailureHandler,
  elementHasPendingStateForTests,
  pendingBarrierRootCountForTests,
  pendingTagWaiterCountForTests,
  pendingUndefinedRootCountForTests,
  resetDeferredActivationForTests,
} from './streaming-deferred.js';
import type { PendingBoundaryUpdates, SpanBypass } from './streaming-deferred.js';
import {
  findBoundaryScript,
  findRangeEndMarkerByPrefix,
  findRangeStartMarkerByPrefix,
  markerlessRecordViolation,
  removeBoundaryScaffolding,
  resolveBoundaryRange,
  resolveSpanRange,
  streamingErrorMessage,
} from './streaming-dom.js';
import type { HydrationRange } from './streaming-dom.js';
import {
  parseBoundaryEnvelope,
  RECORD_KIND_FINAL_CHECKPOINT,
  RECORD_KIND_SPAN_COMPLETION,
  RECORD_KIND_STATE_UPDATE,
  RECORD_KIND_TERMINAL,
  RECORD_KIND_UPDATABLE_CHECKPOINT,
} from './streaming-protocol.js';
import type {
  BoundaryBootstrap,
  SpanCompletionPayload,
} from './streaming-protocol.js';
import { applyStateUpdate } from './streaming-state.js';
import {
  clearRangeState,
  resolveRangeState,
} from './streaming-record-state.js';
import {
  abandonOpenSpans,
  completeSpan,
  hasOpenSpans,
  openSpanCountForTests,
  prepareSpanCompletion,
  registerEnclosingSpans,
  spanHostFor,
} from './streaming-spans.js';

const MAX_QUEUED_BOUNDARIES = 512;
const MAX_UPDATABLE_BOUNDARIES = 128;
const MAX_RETAINED_UPDATE_ROOTS = 50_000;
const BOUNDARY_HYDRATED_EVENT = 'webui:boundary-hydrated';
/** `performance.mark()` prefix; suffixes are runtime BoundaryInstanceIds. */
const BOUNDARY_MARK_PREFIX = 'webui:boundary:';
const UPDATE_MARK_SUFFIX = ':update';
const TERMINAL_MARK = 'webui:streaming:terminal';
const SPAN_MARK_PREFIX = 'webui:span:';

/** Captured once: marks and the slice clock must not re-resolve per commit. */
const perf = (globalThis as { performance?: Performance }).performance;

const queue: Element[] = [];
/** 64-byte bitset tracking committed BoundaryInstanceIds (0..511) for O(1) out-of-order checks. */
const committedBoundaries = new Uint32Array(MAX_QUEUED_BOUNDARIES >>> 5);
let queueHead = 0;
let pumpScheduled = false;
/** True only while a time-sliced drain is yielding between boundaries. */
let slicedDrainActive = false;
let halted = false;
let nextExpectedRecordSequence = 0;
let terminalCommitted = false;
let pendingTerminalSequence: number | null = null;
let terminalValidationScheduled = false;
let coordinatorGeneration = 0;
let retainedUpdateRoots = 0;
let dpuFallback: readonly [() => void, () => void] | null = null;

function clearDpuFallback(): void {
  dpuFallback?.[0]();
  dpuFallback = null;
}

/** Register teardown and synchronous flush for the lazily loaded non-DPU fallback. */
export function setDpuFallback(hooks: readonly [() => void, () => void] | null): void {
  dpuFallback = hooks;
}

/** Halt streaming from an asynchronous fallback load failure. */
export function failStreamingCoordinator(error: unknown): void {
  if (!halted) fail(streamingErrorMessage(error));
}

type UpdatableBoundary = PendingBoundaryUpdates;

const updatableBoundaries = new Map<number, UpdatableBoundary>();

configureStreamingFailureHandler(fail);

/** Enqueue one parser-upgraded sentinel for the shared microtask pump. */
export function enqueueStreamingSentinel(sentinel: Element): void {
  if (halted) {
    discardRejectedBoundary(sentinel);
    abandonDeferredDocumentRoots();
    return;
  }
  // Flush any parsed `<template for>` patches ahead of a following top-level
  // sentinel (`update()` or `terminal`) that arrived in the same chunk.
  dpuFallback?.[1]();
  if (halted) return;
  if (queue.length - queueHead >= MAX_QUEUED_BOUNDARIES) {
    failBoundary(sentinel, `queued boundaries exceed ${MAX_QUEUED_BOUNDARIES}`);
    return;
  }
  queue.push(sentinel);
  if (!pumpScheduled) {
    pumpScheduled = true;
    queueMicrotask(drainQueue);
  }
}

/**
 * Drain the queue.
 *
 * The default is a single uninterrupted pass: it finishes hydration soonest
 * and keeps `webui:hydration-complete` early, which is the right trade for the
 * common case where boundaries arrive spread across the response.
 *
 * Setting `window.__WEBUI_STREAMING_SLICE_MS__` to a positive millisecond
 * budget opts into a time-sliced drain instead. That matters when an
 * intermediary coalesces the response and every boundary lands in one chunk —
 * precisely the single long hydration task streaming exists to avoid. It costs
 * total hydration time and delays the last boundary's interactivity, so it is
 * opt-in rather than the default.
 */
function drainQueue(): void {
  const budget = sliceBudgetMs();
  if (budget > 0) {
    void drainSliced(budget);
    return;
  }
  pumpScheduled = false;
  while (queueHead < queue.length) {
    const sentinel = queue[queueHead++];
    if (!halted) processSentinel(sentinel);
  }
  queue.length = queueHead = 0;
  scheduleTerminalValidation();
}

/** Opt-in millisecond slice budget; `0` keeps the batched drain. */
function sliceBudgetMs(): number {
  const raw = (window as unknown as { __WEBUI_STREAMING_SLICE_MS__?: unknown })
    .__WEBUI_STREAMING_SLICE_MS__;
  return typeof raw === 'number' && raw > 0 ? raw : 0;
}

function nowMs(): number {
  return perf ? perf.now() : Date.now();
}

async function drainSliced(budget: number): Promise<void> {
  const generation = coordinatorGeneration;
  slicedDrainActive = true;
  let deadline = nowMs() + budget;
  while (queueHead < queue.length) {
    const sentinel = queue[queueHead++];
    if (!halted) processSentinel(sentinel);
    if (nowMs() >= deadline) {
      const sched = (globalThis as { scheduler?: { yield?: () => Promise<void> } }).scheduler;
      await (sched?.yield ? sched.yield() : new Promise<void>((r) => setTimeout(r, 0)));
      if (generation !== coordinatorGeneration) {
        slicedDrainActive = false;
        return;
      }
      deadline = nowMs() + budget;
    }
  }
  slicedDrainActive = pumpScheduled = false;
  queue.length = queueHead = 0;
  scheduleTerminalValidation();
}

/** Order synchronously upgraded sentinels by wire sequence when `streaming.js` loads late. */
export function sortInitialUpgradedQueue(): void {
  if (queue.length - queueHead < 2) return;
  const seq = (el: Element): number => {
    const t = findBoundaryScript(el)?.textContent;
    const n = t ? parseInt(t.slice(t.indexOf('[') + 1), 10) : -1;
    return n >= 0 ? n : 1e9;
  };
  queue.sort((a, b) => seq(a) - seq(b));
}

function fail(reason: string): void {
  halted = true;
  clearDpuFallback();
  committedBoundaries.fill(0);
  console.error(`[WebUI] streaming hydration halted: ${reason}.`);
  // Abort before balancing waiters so malformed streams never dispatch the
  // successful completion event while their failure cleanup drains.
  abortStreamingGate();
  abandonPendingWaiters();
  abandonOpenSpans();
  clearUpdatableBoundaries();
  clearRangeState();
  if (typeof window !== 'undefined' && window.__webui) {
    delete (window.__webui as Record<string, unknown>).virtualSeeds;
  }
  settlePendingTerminal(false);
  for (let i = queueHead; i < queue.length; i++) {
    discardRejectedBoundary(queue[i]);
  }
  queue.length = queueHead = 0;
  abandonDeferredDocumentRoots();
}

function failBoundary(sentinel: Element, reason: string): void {
  discardRejectedBoundary(sentinel);
  fail(reason);
}

function discardRejectedBoundary(sentinel: Element): void {
  const scriptEl = findBoundaryScript(sentinel);
  const endMarker = scriptEl ? findRangeEndMarkerByPrefix(scriptEl) : null;
  const startMarker = endMarker ? findRangeStartMarkerByPrefix(endMarker) : null;
  if (startMarker && endMarker) abandonDeferredRange(startMarker, endMarker);
  removeBoundaryScaffolding(sentinel, scriptEl, startMarker, endMarker);
}

function processSentinel(sentinel: Element): void {
  if (terminalCommitted) {
    failBoundary(sentinel, 'record after terminal');
    return;
  }

  const scriptEl = findBoundaryScript(sentinel);
  if (!scriptEl) {
    failBoundary(sentinel, 'missing boundary script');
    return;
  }

  const parsed = parseBoundaryEnvelope(scriptEl.textContent ?? '');
  if (!parsed.ok) {
    failBoundary(sentinel, parsed.reason);
    return;
  }

  const [sequence, kind, target, payload] = parsed.envelope;
  if (sequence !== nextExpectedRecordSequence) {
    failBoundary(
      sentinel,
      `expected sequence ${nextExpectedRecordSequence}, got ${sequence}`,
    );
    return;
  }

  if (kind === RECORD_KIND_STATE_UPDATE || kind === RECORD_KIND_TERMINAL) {
    const terminal = kind === RECORD_KIND_TERMINAL;
    const violation = markerlessRecordViolation(
      scriptEl,
      terminal ? 'terminal' : 'state update',
    );
    if (violation) {
      failBoundary(sentinel, violation);
      return;
    }
    if (terminal) {
      if (hasOpenSpans()) {
        failBoundary(sentinel, 'terminal with open spans');
        return;
      }
      nextExpectedRecordSequence++;
      commitTerminal(sequence, sentinel, scriptEl);
      return;
    }
    const boundary = updatableBoundaries.get(target);
    if (!boundary) {
      failBoundary(sentinel, `boundary ${target} is not updatable`);
      return;
    }
    nextExpectedRecordSequence++;
    commitStateUpdate(
      boundary,
      payload as Record<string, unknown>,
      target,
      sequence,
      sentinel,
      scriptEl,
    );
    return;
  }

  if (kind === RECORD_KIND_SPAN_COMPLETION) {
    const resolved = resolveSpanRange(scriptEl, target);
    if (!resolved.ok) {
      failRangeResolution(sentinel, scriptEl, resolved);
      return;
    }
    nextExpectedRecordSequence++;
    commitRecord(
      true,
      payload as SpanCompletionPayload,
      resolved.range,
      sequence,
      target,
      false,
      sentinel,
      scriptEl,
    );
    return;
  }

  if (
    kind !== RECORD_KIND_FINAL_CHECKPOINT &&
    kind !== RECORD_KIND_UPDATABLE_CHECKPOINT
  ) {
    failBoundary(sentinel, `unsupported streaming record kind ${kind}`);
    return;
  }

  if ((target | 0) !== target || target < 0 || target >= MAX_QUEUED_BOUNDARIES) {
    failBoundary(sentinel, `invalid boundary instance ${target}`);
    return;
  }
  const word = target >>> 5;
  const mask = 1 << (target & 31);
  if (committedBoundaries[word] & mask) {
    failBoundary(sentinel, `duplicate boundary instance ${target}`);
    return;
  }
  const resolved = resolveBoundaryRange(scriptEl, target);
  if (!resolved.ok) {
    failRangeResolution(sentinel, scriptEl, resolved);
    return;
  }

  nextExpectedRecordSequence++;
  committedBoundaries[word] |= mask;
  commitRecord(
    false,
    payload as BoundaryBootstrap,
    resolved.range,
    sequence,
    target,
    kind === RECORD_KIND_UPDATABLE_CHECKPOINT,
    sentinel,
    scriptEl,
  );
}

/**
 * Run one range-hydrating record inside the shared commit shell.
 *
 * Checkpoints and span completions differ only in what they hydrate; the
 * lifecycle accounting, failure policy, scaffold removal, and commit
 * notification are identical, so they are written once here. The body is
 * selected by a numeric op rather than a callback so a commit still allocates
 * nothing, and both the mark and the failure message are built only on the
 * path that actually needs them.
 */
function commitRecord(
  span: boolean,
  payload: BoundaryBootstrap | SpanCompletionPayload,
  range: HydrationRange,
  sequence: number,
  target: number,
  updatable: boolean,
  sentinel: Element,
  scriptEl: Element,
): void {
  markBoundaryPending();
  let committed = false;
  try {
    const state = resolveRangeState(payload, sequence);
    if (span) {
      hydrateSpanCompletion(payload as SpanCompletionPayload, state, range, target);
    } else {
      hydrateCheckpoint(
        payload as BoundaryBootstrap,
        state,
        range,
        target,
        updatable,
      );
    }
    committed = true;
  } catch (error) {
    fail(
      `${span ? 'span' : 'boundary'} ${span ? target : sequence}: ${
        streamingErrorMessage(error)
      }`,
    );
  } finally {
    removeBoundaryScaffolding(
      sentinel,
      scriptEl,
      range.start,
      range.end,
    );
    if (committed) {
      notifyCommit(
        `${span ? SPAN_MARK_PREFIX : BOUNDARY_MARK_PREFIX}${target}`,
        sequence,
        span ? 'span' : 'checkpoint',
      );
    }
    markBoundaryCommitted(false);
  }
}

function hydrateCheckpoint(
  bootstrap: BoundaryBootstrap,
  state: Record<string, unknown> | undefined,
  range: HydrationRange,
  target: number,
  updatable: boolean,
): void {
  let bypass: SpanBypass | undefined;
  const enclosing = bootstrap.enclosingSpanInstanceId;
  if (enclosing !== undefined && range.start?.parentNode) {
    const invalid = registerEnclosingSpans(range.start.parentNode, enclosing);
    if (invalid) throw new Error(invalid);
    // Resolved once per boundary, never per root: the activation walk compares
    // this element by identity, so `TemplateElement` never sees a span
    // attribute name and the always-shipped bundle never carries one.
    const host = spanHostFor(enclosing);
    if (host) bypass = { id: String(enclosing), host };
  }
  applyBoundaryBootstrap(bootstrap, range);
  if (range.start && range.end) {
    const boundary: UpdatableBoundary | undefined = updatable
      ? newUpdatableBoundary()
      : undefined;
    activateRootsBetween(
      range.start,
      range.end,
      state,
      boundary,
      bypass,
    );
    if (boundary) retainUpdatableBoundary(target, boundary);
  } else if (updatable) {
    retainUpdatableBoundary(target, newUpdatableBoundary());
  }
}

function newUpdatableBoundary(): UpdatableBoundary {
  return { roots: [], active: true, retained: 0, pendingRoots: 0 };
}

function hydrateSpanCompletion(
  payload: SpanCompletionPayload,
  state: Record<string, unknown> | undefined,
  range: HydrationRange,
  target: number,
): void {
  const invalid = prepareSpanCompletion(target, range);
  if (invalid) throw new Error(invalid);
  applyBoundaryBootstrap(payload, range);
  // `prepareSpanCompletion` already rejected a markerless range.
  activateRootsBetween(range.start!, range.end!, state);
  completeSpan(target);
}

function failRangeResolution(
  sentinel: Element,
  scriptEl: Element,
  resolved: Exclude<
    ReturnType<typeof resolveBoundaryRange>,
    { readonly ok: true }
  >,
): void {
  if (!resolved.truncated) {
    failBoundary(sentinel, resolved.reason);
    return;
  }
  if (resolved.start) abandonDeferredRange(resolved.start, scriptEl);
  removeBoundaryScaffolding(
    sentinel,
    scriptEl,
    resolved.start,
    null,
  );
  fail(resolved.reason);
}

function retainUpdatableBoundary(
  target: number,
  boundary: UpdatableBoundary,
): void {
  if (updatableBoundaries.size >= MAX_UPDATABLE_BOUNDARIES) {
    throw new Error(`updatable boundaries exceed ${MAX_UPDATABLE_BOUNDARIES}`);
  }
  if (retainedUpdateRoots + boundary.retained > MAX_RETAINED_UPDATE_ROOTS) {
    throw new Error(`retained roots exceed ${MAX_RETAINED_UPDATE_ROOTS}`);
  }
  retainedUpdateRoots += boundary.retained;
  updatableBoundaries.set(target, boundary);
}

function commitStateUpdate(
  boundary: UpdatableBoundary,
  patch: Record<string, unknown>,
  target: number,
  sequence: number,
  sentinel: Element,
  scriptEl: Element,
): void {
  try {
    if (boundary.pendingRoots > 0) {
      if (boundary.patch) {
        Object.assign(boundary.patch, patch);
      } else {
        boundary.patch = Object.assign(
          Object.create(null) as Record<string, unknown>,
          patch,
        );
      }
    }
    for (let i = 0; i < boundary.roots.length; i++) {
      const root = boundary.roots[i];
      if (!applyStateUpdate(root, patch)) {
        throw new Error(`<${root.tagName.toLowerCase()}> lacks setState()`);
      }
    }
    notifyCommit(
      `${BOUNDARY_MARK_PREFIX}${target}${UPDATE_MARK_SUFFIX}`,
      sequence,
      'update',
    );
  } catch (error) {
    fail(`update ${target}: ${streamingErrorMessage(error)}`);
  } finally {
    removeBoundaryScaffolding(sentinel, scriptEl, null, null);
  }
}

function commitTerminal(
  sequence: number,
  sentinel: Element,
  scriptEl: Element,
): void {
  markBoundaryPending();
  clearDpuFallback();
  removeBoundaryScaffolding(sentinel, scriptEl, null, null);
  terminalCommitted = true;
  pendingTerminalSequence = sequence;
  clearRangeState();
  clearUpdatableBoundaries(true);
  scheduleTerminalValidation();
}

function clearUpdatableBoundaries(preservePendingPatches = false): void {
  for (const boundary of updatableBoundaries.values()) {
    boundary.active = false;
    boundary.roots.length = 0;
    if (!preservePendingPatches || boundary.pendingRoots === 0) {
      boundary.patch = undefined;
    }
  }
  updatableBoundaries.clear();
  retainedUpdateRoots = 0;
}

/**
 * Record one committed boundary.
 *
 * The `performance.mark()` is unconditional and carries no listener
 * requirement: a consumer that loads after hydration finished still reads
 * every commit back out of the performance timeline. That is the property an
 * event cannot have — the coordinator installs from a separate async entry, so
 * a listener registered by application code races the first commits and
 * silently misses them.
 *
 * The `CustomEvent` stays debug-gated. It is the live-observation surface;
 * `kind` distinguishes an initial hydration from a later state update, which
 * never rehydrates (rule 15).
 */
function notifyCommit(mark: string, sequence: number, kind: string): void {
  perf?.mark(mark);
  if (
    (window as unknown as { __WEBUI_STREAMING_DEBUG__?: boolean })
      .__WEBUI_STREAMING_DEBUG__ !== true
  ) {
    return;
  }
  window.dispatchEvent(
    new CustomEvent(BOUNDARY_HYDRATED_EVENT, {
      detail: { sequence, terminal: kind === 'terminal', kind },
    }),
  );
}

function scheduleTerminalValidation(): void {
  if (
    pendingTerminalSequence === null ||
    terminalValidationScheduled ||
    slicedDrainActive
  ) {
    return;
  }
  terminalValidationScheduled = true;
  const generation = coordinatorGeneration;
  queueMicrotask(() => {
    if (generation !== coordinatorGeneration) return;
    terminalValidationScheduled = false;
    if (pendingTerminalSequence === null) return;
    if (pumpScheduled || queueHead < queue.length) {
      scheduleTerminalValidation();
      return;
    }
    settlePendingTerminal(!halted);
  });
}

function settlePendingTerminal(success: boolean): void {
  const sequence = pendingTerminalSequence;
  if (sequence === null) return;
  pendingTerminalSequence = null;
  if (success) notifyCommit(TERMINAL_MARK, sequence, 'terminal');
  markBoundaryCommitted(success);
}

/** Install the one-shot parser-completion guard for a truncated stream. */
export function installStreamingTruncationGuard(): void {
  if (typeof document === 'undefined') return;
  const generation = coordinatorGeneration;
  if (document.readyState === 'loading') {
    document.addEventListener(
      'DOMContentLoaded',
      () => onDomContentLoaded(generation),
      { once: true },
    );
  } else {
    queueMicrotask(() => onDomContentLoaded(generation));
  }
}

function onDomContentLoaded(generation: number): void {
  if (generation !== coordinatorGeneration) return;
  if (halted) {
    abandonDeferredDocumentRoots();
    return;
  }
  if (terminalCommitted) return;
  fail('truncated stream before terminal');
}

/** Reset coordinator singletons and invalidate queued promise reactions. */
export function resetStreamingCoordinatorStateForTests(): void {
  resetDeferredActivationForTests();
  abandonOpenSpans();
  settlePendingTerminal(false);
  clearUpdatableBoundaries();
  clearRangeState();
  coordinatorGeneration++;
  clearDpuFallback();
  committedBoundaries.fill(0);
  queue.length = 0;
  queueHead = 0;
  pumpScheduled = false;
  slicedDrainActive = false;
  halted = false;
  nextExpectedRecordSequence = 0;
  terminalCommitted = false;
  pendingTerminalSequence = null;
  terminalValidationScheduled = false;
}

export function isStreamingHaltedForTests(): boolean {
  return halted;
}

export function streamingRetentionStateForTests(): readonly [number, number] {
  return [updatableBoundaries.size, retainedUpdateRoots];
}

export {
  elementHasPendingStateForTests,
  openSpanCountForTests,
  pendingBarrierRootCountForTests,
  pendingTagWaiterCountForTests,
  pendingUndefinedRootCountForTests,
};
