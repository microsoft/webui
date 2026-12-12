// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type {
  BoundaryBootstrap,
  SpanCompletionPayload,
} from './streaming-protocol.js';

type RangePayload = BoundaryBootstrap | SpanCompletionPayload;
type StreamedState = Record<string, unknown> | undefined;

let lastRangeSequence: number | undefined;
let lastRangeState: StreamedState;

/**
 * Resolve one range record's exact state from its complete projection or an
 * ordered reference to the immediately preceding range record.
 */
export function resolveRangeState(
  payload: RangePayload,
  sequence: number,
): StreamedState {
  const isObj = (v: unknown): v is Record<string, unknown> =>
    typeof v === 'object' && v !== null && !Array.isArray(v);
  const reference = payload.stateRef;
  if (reference === undefined) {
    if (payload.stateDelta !== undefined) {
      throw new Error('streaming state delta is missing its stateRef');
    }
    const state = payload.state;
    if (state !== undefined && !isObj(state)) {
      throw new Error('streaming range state must be an object');
    }
    lastRangeSequence = sequence;
    lastRangeState = state === undefined ? undefined : structuredClone(state);
    return state;
  }

  if (!Number.isSafeInteger(reference) || reference < 0 || reference >= sequence) {
    throw new Error(`invalid streaming state reference ${String(reference)}`);
  }
  if (payload.state !== undefined) {
    throw new Error('referenced streaming state must not include complete state');
  }
  if (lastRangeSequence === undefined || reference !== lastRangeSequence) {
    throw new Error(
      `streaming state reference ${reference} does not match prior range record ${lastRangeSequence ?? 'none'}`,
    );
  }

  const delta = payload.stateDelta;
  if (delta !== undefined && !isObj(delta)) {
    throw new Error('streaming state delta must be an object');
  }
  let state = lastRangeState;
  if (delta !== undefined && Object.keys(delta).length > 0) {
    if (state === undefined) throw new Error('streaming state delta references missing base state');
    state = { ...state, ...delta };
  }
  lastRangeSequence = sequence;
  lastRangeState = state;
  return state === undefined ? undefined : structuredClone(state);
}

export function clearRangeState(): void {
  lastRangeSequence = lastRangeState = undefined;
}
