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
import { applyBoundaryBootstrap } from './streaming-bootstrap.js';
import {
  abandonDeferredDocumentRoots,
  abandonDeferredRange,
} from './streaming-cleanup.js';
import {
  activateRootsBetween,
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
  findCommentBefore,
  findRangeEndMarkerByPrefix,
  removeBoundaryScaffolding,
  resolveMarkerRange,
  streamingErrorMessage,
} from './streaming-dom.js';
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
import { streamingHooks } from './streaming-hooks.js';
import { isPlainObject, pendingCatalogStyles } from './element/style-catalog-contract.js';

const MAX_BOUNDARY_OCCURRENCES = 512;
const MAX_QUEUED_RECORDS = 512;
const MAX_REPLAY_RECORDS = 4096;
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
const replay: Element[] = [];
/** 64-byte bitset tracking committed BoundaryInstanceIds (0..511) for O(1) out-of-order checks. */
const committedBoundaries = new Uint32Array(MAX_BOUNDARY_OCCURRENCES >>> 5);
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
let dpuFallback: readonly [(flush?: boolean) => void, (() => void)?] | null = null;
let dpuPaused = false;
let parserCompleted = false;

function clearDpuFallback(flush?: boolean): void {
  dpuFallback?.[0](flush);
  dpuFallback = null;
  dpuPaused = false;
}

function admitReplay(): void {
  while (replay.length && queue.length - queueHead < MAX_QUEUED_RECORDS) {
    queue.push(replay.pop()!);
  }
}

function scheduleDrain(): void {
  if (!pumpScheduled) {
    pumpScheduled = true;
    queueMicrotask(drainQueue);
  }
}

function finishDrain(): void {
  if (dpuPaused) return;
  queue.length = queueHead = 0;
  scheduleTerminalValidation();
  checkParserCompletion();
}

/** Configure teardown/flush hooks and optional pause state for the lazy non-DPU fallback. */
export function configureDpuFallback(
  hooks: readonly [(flush?: boolean) => void, (() => void)?] | null,
  paused?: boolean,
): boolean {
  if (halted || terminalCommitted) {
    hooks?.[0]();
    return false;
  }
  dpuFallback = hooks;
  if (paused !== undefined && !(dpuPaused = paused)) {
    if (queueHead < queue.length) replay.push(...queue.slice(queueHead)), queue.length = queueHead = 0;
    if (replay.length) sortSentinels(replay, true), admitReplay();
    if (queueHead < queue.length || parserCompleted) scheduleDrain();
  }
  return true;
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
  dpuFallback?.[1]?.();
  if (halted) return;
  const buffered = dpuPaused || replay.length > 0;
  const cap = buffered ? MAX_REPLAY_RECORDS : MAX_QUEUED_RECORDS;
  if ((buffered ? replay.length : queue.length - queueHead) >= cap) {
    failBoundary(sentinel, `queued boundaries exceed ${cap}`);
    return;
  }
  if (buffered && !dpuPaused) replay.unshift(sentinel);
  else (buffered ? replay : queue).push(sentinel);
  scheduleDrain();
}

function drainQueue(): void {
  const raw = (window as unknown as { __WEBUI_STREAMING_SLICE_MS__?: unknown })
    .__WEBUI_STREAMING_SLICE_MS__;
  let pausedIdx = 0;
  const compactReplay = (): void => {
    if (pausedIdx && !halted) replay.splice(0, pausedIdx);
    pausedIdx = 0;
  };
  const step = (): boolean => {
    if (halted) return false;
    const inReplay = dpuPaused && queueHead >= queue.length;
    const list = inReplay ? replay : queue;
    const head = inReplay ? pausedIdx : queueHead;
    if (head >= list.length) return false;
    const sentinel = list[head];
    if (!dpuPaused) {
      queueHead++;
      admitReplay();
    }
    if (!processSentinel(sentinel, dpuPaused)) return false;
    if (dpuPaused && !halted) {
      if (inReplay) pausedIdx++;
      else if (++queueHead === queue.length) queue.length = queueHead = 0;
    }
    return true;
  };
  if (typeof raw === 'number' && raw > 0) {
    const generation = coordinatorGeneration;
    const now = (): number => perf?.now() ?? Date.now();
    let deadline = now() + raw;
    if (step()) {
      slicedDrainActive = true;
      void (async () => {
        do {
          if (now() >= deadline) {
            compactReplay();
            await ((globalThis as { scheduler?: { yield?: () => Promise<void> } }).scheduler?.yield?.()
              ?? new Promise<void>((r) => setTimeout(r, 0)));
            if (generation !== coordinatorGeneration) return void (slicedDrainActive = false);
            deadline = now() + raw;
          }
        } while (step());
        compactReplay();
        slicedDrainActive = pumpScheduled = false;
        finishDrain();
      })();
      return;
    }
  }
  pumpScheduled = false;
  while (step());
  compactReplay();
  finishDrain();
}

function sortSentinels(list: Element[], desc = false): void {
  if (list.length < 2) return;
  const m = new Map<Element, number>();
  let prev = -1;
  let ordered = true;
  for (const el of list) {
    const t = findBoundaryScript(el)?.textContent;
    const n = t ? parseInt(t.slice(t.indexOf('[') + 1, 13), 10) : 1e9;
    const s = n >= 0 ? n : 1e9;
    if (s < prev) ordered = false;
    m.set(el, (prev = s));
  }
  if (!ordered) list.sort((a, b) => m.get(a)! - m.get(b)!);
  if (desc) list.reverse();
}

/** Order unconsumed sentinels by wire sequence when `streaming.js` loads late. */
export function sortInitialUpgradedQueue(): void {
  sortSentinels(queue);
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
  streamingHooks.spans?.[3]();
  clearUpdatableBoundaries();
  clearRangeState();
  if (typeof window !== 'undefined') {
    delete (window as { __webui?: { virtualSeeds?: unknown } }).__webui?.virtualSeeds;
  }
  settlePendingTerminal(false);
  while (queueHead < queue.length) discardRejectedBoundary(queue[queueHead++]);
  for (const el of replay) discardRejectedBoundary(el);
  queue.length = queueHead = replay.length = 0;
  abandonDeferredDocumentRoots();
}

function failBoundary(sentinel: Element, reason: string, pausedOnly?: boolean): boolean {
  if (pausedOnly) return false;
  discardRejectedBoundary(sentinel);
  fail(reason);
  return true;
}

function discardRejectedBoundary(sentinel: Element): void {
  const scriptEl = findBoundaryScript(sentinel);
  const endMarker = scriptEl ? findRangeEndMarkerByPrefix(scriptEl) : null;
  const startMarker = endMarker ? findCommentBefore(endMarker, endMarker.data.slice(1)) : null;
  if (startMarker) abandonDeferredRange(startMarker, endMarker!);
  removeBoundaryScaffolding(sentinel, scriptEl, startMarker, endMarker);
}

function processSentinel(sentinel: Element, pausedOnly: boolean): boolean {
  if (terminalCommitted) return failBoundary(sentinel, 'record after terminal', pausedOnly);

  const scriptEl = findBoundaryScript(sentinel);
  if (!scriptEl) return failBoundary(sentinel, 'missing boundary script', pausedOnly);

  const parsed = parseBoundaryEnvelope(scriptEl.textContent ?? '');
  if (!parsed.ok) return failBoundary(sentinel, parsed.reason, pausedOnly);

  const [sequence, kind, target, payload] = parsed.envelope;
  if (sequence !== nextExpectedRecordSequence) {
    return failBoundary(sentinel, `expected sequence ${nextExpectedRecordSequence}, got ${sequence}`, pausedOnly);
  }

  if (kind === RECORD_KIND_STATE_UPDATE || (!pausedOnly && kind === RECORD_KIND_TERMINAL)) {
    const terminal = kind === RECORD_KIND_TERMINAL;
    if (findRangeEndMarkerByPrefix(scriptEl)) {
      return failBoundary(sentinel, `${terminal ? 'terminal' : 'state update'} must be markerless`, pausedOnly);
    }
    if (terminal) {
      if (streamingHooks.spans?.[4]()) return failBoundary(sentinel, 'terminal with open spans');
      nextExpectedRecordSequence++;
      markBoundaryPending();
      clearDpuFallback(true);
      removeBoundaryScaffolding(sentinel, scriptEl);
      terminalCommitted = true;
      pendingTerminalSequence = sequence;
      clearRangeState();
      clearUpdatableBoundaries(true);
      scheduleTerminalValidation();
      return true;
    }
    const boundary = updatableBoundaries.get(target);
    if (!boundary) return failBoundary(sentinel, `boundary ${target} is not updatable`, pausedOnly);
    if (pausedOnly && !isPlainObject(payload)) return false;
    nextExpectedRecordSequence++;
    try {
      if (boundary[3]) {
        Object.assign(
          boundary[4] ??= Object.create(null) as Record<string, unknown>,
          payload as Record<string, unknown>,
        );
      }
      for (const root of boundary[0]) {
        if (!applyStateUpdate(root, payload as Record<string, unknown>)) {
          throw new Error(`<${root.tagName.toLowerCase()}> lacks setState()`);
        }
      }
      notifyCommit(`${BOUNDARY_MARK_PREFIX}${target}${UPDATE_MARK_SUFFIX}`, sequence, 'update');
    } catch (error) {
      fail(`update ${target}: ${streamingErrorMessage(error)}`);
    } finally {
      removeBoundaryScaffolding(sentinel, scriptEl);
    }
    return true;
  }
  if (pausedOnly) return false;

  const isSpan = kind === RECORD_KIND_SPAN_COMPLETION;
  if (!isSpan && kind !== RECORD_KIND_FINAL_CHECKPOINT && kind !== RECORD_KIND_UPDATABLE_CHECKPOINT) {
    return failBoundary(sentinel, `unsupported streaming record kind ${kind}`);
  }
  const word = target >>> 5;
  const bit = 1 << (target & 31);
  if (!isSpan) {
    if ((target >>> 0) !== target || target >= MAX_BOUNDARY_OCCURRENCES) {
      return failBoundary(sentinel, `invalid boundary instance ${target}`);
    }
    if (committedBoundaries[word] & bit) {
      return failBoundary(sentinel, `duplicate boundary instance ${target}`);
    }
  }
  const range = resolveMarkerRange(scriptEl, target, isSpan);
  if (typeof range[0] === 'string') {
    const [reason, truncatedStart] = range as readonly [string, Comment | null | false];
    if (truncatedStart === false) return failBoundary(sentinel, reason);
    if (truncatedStart) abandonDeferredRange(truncatedStart, scriptEl);
    removeBoundaryScaffolding(sentinel, scriptEl, truncatedStart);
    fail(reason);
    return true;
  }

  const [rangeStart, rangeEnd] = range as readonly [Comment | null, Comment | null];
  nextExpectedRecordSequence++;
  if (!isSpan) committedBoundaries[word] |= bit;
  const updatable = kind === RECORD_KIND_UPDATABLE_CHECKPOINT;
  markBoundaryPending();
  let committed = false;
  try {
    const state = resolveRangeState(payload as BoundaryBootstrap | SpanCompletionPayload, sequence);
    const spans = streamingHooks.spans;
    const noSpans = 'spans disabled';
    let bypass: SpanBypass | undefined;
    let boundary: UpdatableBoundary | undefined;
    if (isSpan) {
      const invalid = spans ? spans[1](target, range as readonly [Comment | null, Comment | null]) : noSpans;
      if (invalid) throw new Error(invalid);
    } else {
      const enclosing = (payload as BoundaryBootstrap).enclosingSpanInstanceId;
      if (enclosing !== undefined && rangeStart?.parentNode) {
        const res = spans ? spans[0](rangeStart.parentNode, enclosing) : noSpans;
        if (typeof res === 'string') throw new Error(res);
        bypass = res;
      }
      if (updatable) boundary = [[], true, 0, 0];
    }
    applyBoundaryBootstrap(payload as BoundaryBootstrap | SpanCompletionPayload, range as readonly [Comment | null, Comment | null]);
    if (rangeStart && rangeEnd) {
      activateRootsBetween(rangeStart, rangeEnd, state, boundary, bypass);
    }
    if (isSpan) {
      spans![2](target);
    } else if (boundary) {
      if (updatableBoundaries.size >= MAX_UPDATABLE_BOUNDARIES) {
        throw new Error(`updatable boundaries exceed ${MAX_UPDATABLE_BOUNDARIES}`);
      }
      if (retainedUpdateRoots + boundary[2] > MAX_RETAINED_UPDATE_ROOTS) {
        throw new Error(`retained roots exceed ${MAX_RETAINED_UPDATE_ROOTS}`);
      }
      retainedUpdateRoots += boundary[2];
      updatableBoundaries.set(target, boundary);
    }
    committed = true;
  } catch (error) {
    fail(
      `${isSpan ? 'span' : 'boundary'} ${isSpan ? target : sequence}: ${streamingErrorMessage(error)}`,
    );
  } finally {
    removeBoundaryScaffolding(sentinel, scriptEl, rangeStart, rangeEnd);
    if (committed) {
      notifyCommit(
        `${isSpan ? SPAN_MARK_PREFIX : BOUNDARY_MARK_PREFIX}${target}`,
        sequence,
        isSpan ? 'span' : 'checkpoint',
      );
    }
    markBoundaryCommitted(false);
  }
  return true;
}

function clearUpdatableBoundaries(preservePendingPatches = false): void {
  for (const boundary of updatableBoundaries.values()) {
    boundary[1] = false;
    boundary[0].length = 0;
    if (!preservePendingPatches || boundary[3] === 0) {
      boundary[4] = undefined;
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
  if ((window as unknown as { __WEBUI_STREAMING_DEBUG__?: boolean }).__WEBUI_STREAMING_DEBUG__ === true) {
    window.dispatchEvent(
      new CustomEvent(BOUNDARY_HYDRATED_EVENT, {
        detail: { sequence, terminal: kind === 'terminal', kind },
      }),
    );
  }
}

function scheduleTerminalValidation(): void {
  if (pendingTerminalSequence === null || terminalValidationScheduled || slicedDrainActive) return;
  terminalValidationScheduled = true;
  const generation = coordinatorGeneration;
  queueMicrotask(() => {
    if (generation !== coordinatorGeneration) return;
    terminalValidationScheduled = false;
    if (pendingTerminalSequence === null) return;
    if (pumpScheduled || queueHead < queue.length || replay.length) scheduleTerminalValidation();
    else settlePendingTerminal(!halted);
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
  const g = coordinatorGeneration;
  const run = (): void => {
    if (g !== coordinatorGeneration) return;
    parserCompleted = true;
    checkParserCompletion();
  };
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', run, { once: true });
  } else {
    queueMicrotask(run);
  }
}

function checkParserCompletion(): void {
  if (!parserCompleted || dpuPaused || slicedDrainActive || pumpScheduled || queueHead < queue.length || replay.length) return;
  if (halted) abandonDeferredDocumentRoots();
  else if (!terminalCommitted) fail('truncated stream before terminal');
}

/** Reset coordinator singletons and invalidate queued promise reactions. */
export function resetStreamingCoordinatorStateForTests(): void {
  resetDeferredActivationForTests();
  streamingHooks.spans?.[3]();
  settlePendingTerminal(false);
  clearUpdatableBoundaries();
  clearRangeState();
  if (typeof document !== 'undefined') pendingCatalogStyles.delete(document);
  coordinatorGeneration++;
  clearDpuFallback();
  committedBoundaries.fill(0);
  queue.length = queueHead = replay.length = nextExpectedRecordSequence = 0;
  pumpScheduled = slicedDrainActive = halted = terminalCommitted = terminalValidationScheduled = parserCompleted = false;
  pendingTerminalSequence = null;
}

export function isStreamingHaltedForTests(): boolean {
  return halted;
}

export function streamingRetentionStateForTests(): readonly [number, number] {
  return [updatableBoundaries.size, retainedUpdateRoots];
}

export function openSpanCountForTests(): number {
  return streamingHooks.spans?.[4]() ?? 0;
}

export {
  elementHasPendingStateForTests,
  pendingBarrierRootCountForTests,
  pendingTagWaiterCountForTests,
  pendingUndefinedRootCountForTests,
};
