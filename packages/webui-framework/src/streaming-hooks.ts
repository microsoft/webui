// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { ComponentStyles } from './element/style-catalog.js';
import type { PendingBoundaryUpdates, SpanBypass } from './streaming-deferred.js';
import type { HydrationRange } from './streaming-dom.js';
import type { StreamedComponentStyles } from './streaming-protocol.js';

export type StreamingSpansBridge = readonly [
  resolveBypass: (renderRoot: Node, id: number) => SpanBypass | string | undefined,
  prepareCompletion: (id: number, range: HydrationRange, pendingDeferred?: number) => string | null,
  complete: (
    id: number,
    pendingDeferred?: number,
    state?: Record<string, unknown>,
  ) => void,
  abandon: () => void,
  openCount: () => number,
  isParkedHost: (el: Element) => boolean,
  resolveDeferred: (
    id: number | undefined,
    state: Record<string, unknown> | undefined,
    updates?: PendingBoundaryUpdates,
  ) => readonly [
    host: Element,
    state: Record<string, unknown> | undefined,
    updates?: PendingBoundaryUpdates,
  ] | null,
];

export type StreamingStyleResolver = (
  styles: StreamedComponentStyles | ComponentStyles,
  range?: HydrationRange,
) => void;

export type StreamingStaticHostsBridge = readonly [
  requestForTag: (tag: string, onFailure: (error: unknown) => void) => boolean,
  invalidate: (reset?: boolean) => void,
];

export const streamingHooks: {
  p?: StreamingSpansBridge;
  y?: StreamingStyleResolver;
  h?: StreamingStaticHostsBridge;
} = {};
