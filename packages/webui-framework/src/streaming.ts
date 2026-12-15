// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Progressive streaming hydration facade.
 *
 * The runtime is split by concern so protocol parsing, DOM range resolution,
 * deferred activation, bootstrap merging, and installation stay independently
 * reviewable while bundling into the same opt-in streaming entry.
 */

import {
  resetStreamingCoordinatorStateForTests,
} from './streaming-coordinator.js';
import {
  installStreamingCoordinator as installCoreCoordinator,
  resetStreamingInstallForTests,
} from './streaming-install.js';
import { streamingSpans } from './streaming-spans.js';
import { streamingStaticHosts } from './streaming-template-hosts.js';
import { streamingStyles } from './streaming-styles-entry.js';

const installTestStaticHosts = streamingStaticHosts(() =>
  import('./static-hosts.js').then((m) => m.staticHosts()),
);

// Register all optional streaming capabilities for the batteries-included
// facade and unit-test entry points.
streamingSpans();
streamingStyles();
installTestStaticHosts();

export function installStreamingCoordinator(): void {
  streamingSpans();
  streamingStyles();
  installTestStaticHosts();
  installCoreCoordinator();
}

export {
  enqueueStreamingSentinel as __enqueueSentinelForTests,
  elementHasPendingStateForTests as __elementHasPendingStateForTests,
  installStreamingTruncationGuard as __installTruncationGuardForTests,
  isStreamingHaltedForTests as __isHaltedForTests,
  pendingTagWaiterCountForTests as __pendingTagWaiterCountForTests,
  pendingUndefinedRootCountForTests as __pendingUndefinedRootCountForTests,
  streamingRetentionStateForTests as __streamingRetentionStateForTests,
} from './streaming-coordinator.js';
export { parseBoundaryEnvelope } from './streaming-protocol.js';
export type {
  BoundaryBootstrap,
  BoundaryEnvelope,
  ParseBoundaryEnvelopeResult,
} from './streaming-protocol.js';

/** Reset every document-scoped streaming singleton between pipeline tests. */
export function __resetStreamingCoordinatorForTests(): void {
  resetStreamingCoordinatorStateForTests();
  resetStreamingInstallForTests();
}
