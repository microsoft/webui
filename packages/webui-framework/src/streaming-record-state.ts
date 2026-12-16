// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { throwStreamingError as bad } from './streaming-dom.js';
import {
  isPlainObject as isObj,
  type BoundaryBootstrap,
  type SpanCompletionPayload,
} from './streaming-protocol.js';

type RangePayload = BoundaryBootstrap | SpanCompletionPayload;
type StreamedState = Record<string, unknown> | undefined;

let lastRangeSequence: number | undefined;
let lastRangeState: StreamedState;

function cloneState(s: Record<string, unknown>): Record<string, unknown> {
  for (const v of Object.values(s)) if (v && typeof v === 'object') return structuredClone(s);
  return { ...s };
}

/**
 * Resolve one range record's exact state from its complete projection or an
 * ordered reference to the immediately preceding range record.
 */
export function resolveRangeState(
  payload: RangePayload,
  sequence: number,
): StreamedState {
  const { stateRef: reference, stateDelta: delta, state: incoming } = payload;
  if (reference === undefined) {
    if (delta !== undefined) bad('streaming state delta is missing its stateRef');
    if (incoming !== undefined && !isObj(incoming)) bad('streaming range state must be an object');
    lastRangeSequence = sequence;
    lastRangeState = incoming && cloneState(incoming);
    return incoming;
  }

  if (!Number.isSafeInteger(reference) || reference < 0 || reference >= sequence) {
    bad(`invalid streaming state reference ${String(reference)}`);
  }
  if (incoming !== undefined) bad('referenced streaming state must not include complete state');
  if (reference !== lastRangeSequence) {
    bad(`streaming state reference ${reference} does not match prior range record ${lastRangeSequence ?? 'none'}`);
  }

  if (delta !== undefined && !isObj(delta)) bad('streaming state delta must be an object');
  let state = lastRangeState;
  if (delta !== undefined && Object.keys(delta).length > 0) {
    if (state === undefined) bad('streaming state delta references missing base state');
    state = { ...state, ...delta };
  }
  lastRangeSequence = sequence;
  lastRangeState = state;
  return state && cloneState(state);
}

export function clearRangeState(): void {
  lastRangeSequence = lastRangeState = undefined;
}
