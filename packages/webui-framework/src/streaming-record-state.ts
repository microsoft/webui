// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import { isPlainObject as isObj } from './element/style-catalog-contract.js';
import type {
  BoundaryBootstrap,
  SpanCompletionPayload,
} from './streaming-protocol.js';

type RangePayload = BoundaryBootstrap | SpanCompletionPayload;
type StreamedState = Record<string, unknown> | undefined;

let lastRangeSequence: number | undefined;
let lastRangeState: StreamedState;

function cloneState(s: Record<string, unknown>): Record<string, unknown> {
  for (const k in s) if (Object.hasOwn(s, k) && s[k] && typeof s[k] === 'object') return structuredClone(s);
  return { ...s };
}

function bad(msg: string): never {
  throw new Error(msg);
}

/**
 * Resolve one range record's exact state from its complete projection or an
 * ordered reference to the immediately preceding range record.
 */
export function resolveRangeState(
  payload: RangePayload,
  sequence: number,
): StreamedState {
  const reference = payload.stateRef;
  if (reference === undefined) {
    if (payload.stateDelta !== undefined) bad('streaming state delta is missing its stateRef');
    const state = payload.state;
    if (state !== undefined && !isObj(state)) bad('streaming range state must be an object');
    lastRangeSequence = sequence;
    lastRangeState = state && cloneState(state);
    return state;
  }

  if (!Number.isSafeInteger(reference) || reference < 0 || reference >= sequence) {
    bad(`invalid streaming state reference ${String(reference)}`);
  }
  if (payload.state !== undefined) bad('referenced streaming state must not include complete state');
  if (lastRangeSequence === undefined || reference !== lastRangeSequence) {
    bad(`streaming state reference ${reference} does not match prior range record ${lastRangeSequence ?? 'none'}`);
  }

  const delta = payload.stateDelta;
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
