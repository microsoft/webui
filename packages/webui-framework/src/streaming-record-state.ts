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
let lastRangeState: Record<string, unknown> | undefined;

function cloneState(s: Record<string, unknown>): Record<string, unknown> {
  for (const k in s) if (s[k] && typeof s[k] === 'object') return structuredClone(s);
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
    if (delta !== undefined || (incoming !== undefined && !isObj(incoming))) {
      if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
        bad(
          delta !== undefined
            ? 'streaming state delta is missing its stateRef'
            : 'streaming range state must be an object',
        );
      }
      badState();
    }
    if (incoming) {
      for (const _ in incoming) {
        lastRangeSequence = sequence;
        lastRangeState = cloneState(incoming);
        break;
      }
    }
    return incoming;
  }

  if (
    (reference >>> 0) !== reference
    || reference >= sequence
    || incoming !== undefined
    || reference !== lastRangeSequence
    || (delta !== undefined && !isObj(delta))
  ) {
    if (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__) {
      bad(
        (reference >>> 0) !== reference || reference >= sequence
          ? `invalid streaming state reference ${String(reference)}`
          : incoming !== undefined
            ? 'referenced streaming state must not include complete state'
            : reference !== lastRangeSequence
              ? `streaming state reference ${reference} has no prior range record`
              : 'streaming state delta must be an object',
      );
    }
    badState();
  }
  const state = delta ? { ...lastRangeState!, ...delta } : lastRangeState!;
  lastRangeSequence = sequence;
  lastRangeState = state;
  return cloneState(state);
}

export function clearRangeState(): void {
  lastRangeSequence = lastRangeState = undefined;
}
