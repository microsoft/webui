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

/**
 * Single retained base for `stateRef`: always the most recent non-empty range
 * record in the current response. Empty `{}` / stateless range records leave
 * this slot intact so out-of-order deferred patches can still reference the
 * prior non-empty snapshot in O(1) retained memory.
 */
let lastRangeSequence: number | undefined;
let lastRangeState: StreamedState;

function cloneState(s: Record<string, unknown>): Record<string, unknown> {
  for (const v of Object.values(s)) if (v && typeof v === 'object') return structuredClone(s);
  return { ...s };
}

declare const __WEBUI_DEV__: boolean;

function badState(): never {
  bad('invalid streaming state');
}

/**
 * Resolve one range record's exact state from its complete projection or a
 * backward reference to the most recent non-empty range record in the same
 * response.
 */
export function resolveRangeState(
  payload: RangePayload,
  sequence: number,
): StreamedState {
  const { stateRef: reference, stateDelta: delta, state: incoming } = payload;
  if (reference === undefined) {
    if (delta !== undefined) {
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad('streaming state delta is missing its stateRef');
      badState();
    }
    if (incoming !== undefined && !isObj(incoming)) {
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad('streaming range state must be an object');
      badState();
    }
    if (incoming && Object.keys(incoming).length) {
      lastRangeSequence = sequence;
      lastRangeState = cloneState(incoming);
    }
    return incoming;
  }

  if ((reference >>> 0) !== reference || reference >= sequence) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad(`invalid streaming state reference ${String(reference)}`);
    badState();
  }
  if (incoming !== undefined) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad('referenced streaming state must not include complete state');
    badState();
  }
  if (reference !== lastRangeSequence) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      bad(`streaming state reference ${reference} has no prior range record`);
    }
    badState();
  }

  if (delta !== undefined && !isObj(delta)) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad('streaming state delta must be an object');
    badState();
  }
  let state = lastRangeState;
  if (delta !== undefined && Object.keys(delta).length > 0) {
    if (state === undefined) {
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) bad('streaming state delta references missing base state');
      badState();
    }
    state = { ...state, ...delta };
  }
  lastRangeSequence = sequence;
  lastRangeState = state;
  return state && cloneState(state);
}

export function clearRangeState(): void {
  lastRangeSequence = lastRangeState = undefined;
}
