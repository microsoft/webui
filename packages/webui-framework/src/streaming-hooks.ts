// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import type { ComponentStyles } from './element/style-catalog.js';
import type { SpanBypass } from './streaming-deferred.js';
import type { HydrationRange } from './streaming-dom.js';
import type { StreamedComponentStyles } from './streaming-protocol.js';

export type StreamingSpansBridge = readonly [
  resolveBypass: (renderRoot: Node, id: number) => SpanBypass | string | undefined,
  prepareCompletion: (id: number, range: HydrationRange) => string | null,
  complete: (id: number) => void,
  abandon: () => void,
  openCount: () => number,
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
  spans?: StreamingSpansBridge;
  styles?: StreamingStyleResolver;
  staticHosts?: StreamingStaticHostsBridge;
} = {};
