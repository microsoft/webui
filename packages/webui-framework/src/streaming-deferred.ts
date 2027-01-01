// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

import {
  markLateActivationPending,
  settleLateActivation,
} from './lifecycle.js';
import type { HydrationEvent } from './hydration-completion-contract.js';
import {
  abandonDeferredDescendants,
  abandonDeferredElement,
  abandonDeferredRange,
  removeStreamingAttributes,
} from './streaming-cleanup.js';
import {
  firstNodeWithin,
  MAX_ELEMENTS_PER_BOUNDARY,
  MAX_MARKER_SCAN_NODES,
  nextAfterSubtreeWithin,
  nextWithinRoot,
  STREAMING_ENCLOSING_SPAN_ATTR,
  streamingErrorMessage,
  tagOf,
  throwStreamingError,
} from './streaming-dom.js';
import {
  ACTIVATION_ACTIVATED,
  ACTIVATION_ANCESTOR_BARRIER,
  ACTIVATION_MISSING_TEMPLATE,
  ACTIVATION_STATIC_HOST_OPT_OUT,
  registerStreamingRootResume,
  STREAMED_HOST_ATTR,
  STREAMING_BOUNDARY_ACTIVATE,
} from './streaming-mode.js';
import { applyStateUpdate } from './streaming-state.js';
import { streamingHooks } from './streaming-hooks.js';
import { staticHostsInstalled } from './element/style-catalog-contract.js';
import { aotRegistry, aotRuntimeReady } from './element/registry.js';

function needsAotStaticHost(tag: string): boolean {
  if (typeof window < 'u' && window.__webui?.templateHostExclusions?.has(tag)) return false;
  const spec = aotRegistry.get(tag);
  return spec ? !!spec.th : !!(typeof window < 'u' && window.__webui?.staticHosts?.includes(tag));
}

declare const __WEBUI_DEV__: boolean;

// Coordinator-internal walk results, deliberately in a decade disjoint from the
// shared `ACTIVATION_*` outcomes (1..4) declared in `streaming-mode.ts`. Both
// spaces travel through the same `number`, so overlapping them once made an
// ancestor barrier indistinguishable from a definition-deferred element.
export const ELEMENT_IGNORED = 10;
export const ELEMENT_DEFERRED = 11;
export const ELEMENT_LIMIT_FAILURE = 12;
export const ELEMENT_ACTIVATED_FROM_PENDING = 13;
export const ELEMENT_BARRIER_LIMIT_FAILURE = 14;
/** A hook returned something outside the shared activation contract. */
export const ELEMENT_INVALID_OUTCOME = 15;
export const ELEMENT_MISSING_STATIC_HOSTS = 16;
const MAX_PENDING_UNDEFINED_ROOTS = MAX_MARKER_SCAN_NODES;
const MAX_PENDING_BARRIER_ROOTS = MAX_MARKER_SCAN_NODES;

type BoundaryActivatable = Element & {
  // Typed as `number`, not `ActivationOutcome`: the hook may belong to a
  // foreign element that never saw this contract, so the value is validated
  // once in `invokeActivationHook` instead of being trusted by the type.
  [STREAMING_BOUNDARY_ACTIVATE]?: (
    state?: Record<string, unknown>,
    bypassAncestor?: Element,
  ) => number;
};

/**
 * The one unfinished component host an early boundary's marked roots may skip.
 *
 * Allocated once per boundary that declares an enclosing span, never per root.
 * `id` is the canonical decimal SpanInstanceId the compiler wrote onto both the
 * host (`data-ws-span`) and the entitled early roots (`data-ws-enclosing`);
 * `host` is the element that attribute already resolved to. Matching here and
 * handing the element itself to the activation hook is what keeps every span
 * attribute name out of the always-shipped bundle.
 */
export type SpanBypass = readonly [id: string, host: Element];

// Both host kinds opt out for marker cleanup, but only the full dormant host
// exposes setState and can accept later boundary patches.
function retainsBoundaryUpdates(el: Element, outcome: number): boolean {
  return outcome === ACTIVATION_ACTIVATED
    || (
      outcome === ACTIVATION_STATIC_HOST_OPT_OUT
      && typeof (el as Element & { setState?: unknown }).setState === 'function'
    );
}

/**
 * Everything one deferred root must replay when it finally activates.
 *
 * Kept off the element: deleting temporary own properties after custom-element
 * upgrade leaves every instance with persistent dictionary-mode storage.
 */
type PendingRootRecord = readonly [
  state: Record<string, unknown> | undefined,
  updates: PendingBoundaryUpdates | undefined,
  bypass: SpanBypass | undefined,
];

const pendingTagWaiters = new Map<string, Set<Element>>();
const pendingBarrierRoots = new Set<Element>();
let pendingUndefinedRoots = 0;
let activationGeneration = 0;
let templateHostRuntimeRequested = false;
let failureHandler: ((reason: string) => void) | null = null;
/**
 * The offending value behind the most recent `ELEMENT_INVALID_OUTCOME`.
 *
 * A scalar rather than a carried payload so the rejection costs no allocation
 * on a path the coordinator takes for every marked root. Every caller reads it
 * in the same turn it observes the result, before any further hook can run.
 */
let invalidActivationOutcome: unknown;

const pendingRootRecords = new WeakMap<Element, PendingRootRecord>();
registerStreamingRootResume(resumeRetainedElement);

/**
 * One boundary-owned shallow patch shared by every deferred root:
 * `[roots, active, retained, pendingRoots, patch?]`.
 */
export type PendingBoundaryUpdates = [
  roots: Element[],
  active: boolean,
  retained: number,
  pendingRoots: number,
  patch?: Record<string, unknown>,
  /** Dedicated owner-span update mirror for deferred component boundaries. */
  mirror?: PendingBoundaryUpdates,
];

/** Install the coordinator's fatal-error callback once for this document. */
export function configureStreamingFailureHandler(
  handler: (reason: string) => void,
): void {
  failureHandler = handler;
}

function fail(reason: string): void {
  if (failureHandler) failureHandler(reason);
  else throwStreamingError(reason);
}

function outcomeFailure(tag: string, outcome: number): string | null {
  return outcome === ACTIVATION_MISSING_TEMPLATE
    ? `missing template for <${tag}>`
    : outcome === ELEMENT_MISSING_STATIC_HOSTS
      ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
        ? `scriptless <${tag}> requires { staticHosts: streamingStaticHosts(...) } from '@microsoft/webui-framework/streaming/static-hosts.js' in startStreaming()`
        : `streamingStaticHosts required: <${tag}>`)
      : outcome === ELEMENT_INVALID_OUTCOME
        ? (typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
          ? `<${tag}> returned unrecognized streaming activation outcome ${String(invalidActivationOutcome)}`
          : `invalid outcome: <${tag}>`)
        : outcome === ELEMENT_LIMIT_FAILURE
          ? `> ${MAX_PENDING_UNDEFINED_ROOTS} pending`
          : outcome === ELEMENT_BARRIER_LIMIT_FAILURE
            ? `> ${MAX_PENDING_BARRIER_ROOTS} barriers`
            : null;
}

function joinBoundaryUpdates(
  el: Element,
  updates: PendingBoundaryUpdates,
): void {
  if (updates[1]) updates[0].push(el);
  const patch = updates[4];
  const err = patch && Object.keys(patch).length && applyStateUpdate(el, patch);
  if (err) fail(err);
}

function isMissingStaticHostTag(tag: string): boolean {
  return !streamingHooks.h && !staticHostsInstalled && needsAotStaticHost(tag);
}

/** Fail if any deferred scriptless `th` waiter still lacks a static-host runtime. */
export function checkPendingStaticHosts(): void {
  for (const tag of pendingTagWaiters.keys()) {
    if (isMissingStaticHostTag(tag)) return fail(outcomeFailure(tag, ELEMENT_MISSING_STATIC_HOSTS)!);
  }
}

/**
 * Activate one marked root or retain it behind one per-tag definition waiter.
 *
 * The caller has already confirmed the `STREAMED_HOST_ATTR` marker. Re-reading
 * it here would double the attribute lookups on the boundary scan, which is the
 * hottest loop in streaming hydration.
 */
function activateMarkedElement(
  el: Element,
  state: Record<string, unknown> | undefined,
  updates?: PendingBoundaryUpdates,
  bypass?: SpanBypass,
): number {
  const tag = tagOf(el);
  if (!tag.includes('-')) return ELEMENT_IGNORED;

  const defined = customElements.get(tag);
  if (pendingRootRecords.has(el)) {
    if (defined) return pendingBarrierRoots.has(el) ? activatePendingBarrierRoot(el) : ELEMENT_DEFERRED;
  } else if (defined) {
    const outcome = invokeActivationHook(el, state, bypass);
    if (outcome !== ACTIVATION_ANCESTOR_BARRIER) return outcome;
    if (pendingBarrierRoots.size >= MAX_PENDING_BARRIER_ROOTS) return ELEMENT_BARRIER_LIMIT_FAILURE;
    stashPendingRecord(el, state, updates, bypass);
    pendingBarrierRoots.add(el);
    return ELEMENT_DEFERRED;
  } else {
    if (isMissingStaticHostTag(tag)) {
      if (aotRuntimeReady) return ELEMENT_MISSING_STATIC_HOSTS;
      ((window.__webui ??= {}) as { __sh?: () => void }).__sh = checkPendingStaticHosts;
    }
    if (pendingUndefinedRoots >= MAX_PENDING_UNDEFINED_ROOTS) return ELEMENT_LIMIT_FAILURE;
    stashPendingRecord(el, state, updates, bypass);
  }
  let roots = pendingTagWaiters.get(tag);
  if (!roots) {
    pendingTagWaiters.set(tag, (roots = new Set()));
    markLateActivationPending();
    const generation = activationGeneration;
    customElements.whenDefined(tag).then(() => onTagDefined(tag, generation));
    if (!templateHostRuntimeRequested && streamingHooks.h) {
      templateHostRuntimeRequested = streamingHooks.h[0](tag, (error: unknown) => {
        if (generation === activationGeneration) {
          fail(`failed to load template-host runtime: ${streamingErrorMessage(error)}`);
        }
      });
    }
  }
  if (!roots.has(el)) {
    roots.add(el);
    pendingUndefinedRoots++;
  }
  return ELEMENT_DEFERRED;
}

function resumeRetainedElement(el: Element): boolean {
  if (!pendingRootRecords.has(el)) return false;
  const tag = tagOf(el);
  if (pendingBarrierRoots.has(el)) {
    try {
      const err = outcomeFailure(tag, activatePendingBarrierRoot(el, 1));
      if (err) {
        abandonDeferredTree(el);
        fail(err);
      }
    } catch (error) {
      abandonDeferredDescendants(el);
      reportActivationFailure(tag, error);
    }
  } else {
    const roots = pendingTagWaiters.get(tag);
    if (roots?.has(el)) activatePendingRoot(tag, roots, el);
  }
  return true;
}

function activatePendingBarrierRoot(el: Element, walk?: 1): number {
  if (!pendingBarrierRoots.delete(el)) return ELEMENT_IGNORED;
  const [record, updates] = takePending(el);
  try {
    const outcome = resumeRetainedRoot(el, record, updates, walk);
    return outcome === ACTIVATION_ANCESTOR_BARRIER
      ? ELEMENT_DEFERRED
      : outcome === ACTIVATION_MISSING_TEMPLATE || outcome === ELEMENT_INVALID_OUTCOME
        ? outcome
        : ELEMENT_ACTIVATED_FROM_PENDING;
  } finally {
    if (updates?.[3] === 0) updates[4] = undefined;
  }
}

function resumeRetainedRoot(
  el: Element,
  record: PendingRootRecord | undefined,
  updates: PendingBoundaryUpdates | undefined,
  walk?: 1,
): number {
  const state = record?.[0], bypass = record?.[2];
  const outcome = invokeActivationHook(el, state, bypass);
  if (outcome === ACTIVATION_ANCESTOR_BARRIER) {
    stashPendingRecord(el, state, updates, bypass);
    pendingBarrierRoots.add(el);
  } else if (outcome <= ACTIVATION_STATIC_HOST_OPT_OUT) {
    if (updates && retainsBoundaryUpdates(el, outcome)) joinBoundaryUpdates(el, updates);
    if (walk) {
      const failure = activateDeferredTree(
        firstNodeWithin(el),
        el,
        null,
        state,
        updates?.[2]! < 0 ? undefined : updates,
        bypass,
      );
      if (failure) fail(failure);
    }
  }
  return outcome;
}

function onTagDefined(tag: string, generation: number): void {
  if (generation !== activationGeneration) return;
  const roots = pendingTagWaiters.get(tag);
  if (!roots) return;

  for (const el of roots) {
    if (!el.isConnected) {
      try {
        customElements.upgrade(el);
      } catch (error) {
        return fail(
          typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? `detached <${tag}> upgrade: ${streamingErrorMessage(error)}`
            : streamingErrorMessage(error),
        );
      }
      if (el.hasAttribute(STREAMED_HOST_ATTR) && typeof (el as BoundaryActivatable)[STREAMING_BOUNDARY_ACTIVATE] !== 'function') {
        return fail(
          typeof __WEBUI_DEV__ === 'undefined' || __WEBUI_DEV__
            ? `detached <${tag}> missing activation hook`
            : `missing hook: <${tag}>`,
        );
      }
    }
    activatePendingRoot(tag, roots, el);
  }
}

function activatePendingRoot(
  tag: string,
  roots: Set<Element>,
  el: Element,
): void {
  if (!roots.delete(el)) return;
  pendingUndefinedRoots--;
  const [record, updates] = takePending(el);
  try {
    const outcome = resumeRetainedRoot(el, record, updates, 1);
    const err = outcomeFailure(
      tag,
      outcome === ACTIVATION_ANCESTOR_BARRIER && pendingBarrierRoots.size > MAX_PENDING_BARRIER_ROOTS
        ? ELEMENT_BARRIER_LIMIT_FAILURE
        : outcome,
    );
    if (err) {
      abandonDeferredTree(el);
      return fail(err);
    }
  } catch (error) {
    abandonDeferredDescendants(el);
    reportActivationFailure(tag, error);
  } finally {
    if (updates?.[3] === 0) updates[4] = undefined;
    if (roots.size === 0 && pendingTagWaiters.get(tag) === roots) {
      pendingTagWaiters.delete(tag);
      settleLateActivation();
    }
  }
}

/** Activate marked roots in one allocation-free, parent-first range or host walk. */
export function activateRootsBetween(
  startMarker: Comment | Element,
  endMarker: Comment | null,
  state: Record<string, unknown> | undefined,
  updates?: PendingBoundaryUpdates,
  bypass?: SpanBypass,
): void {
  const root = startMarker.parentNode;
  const next = startMarker.nextSibling;
  const failure = root
    ? activateDeferredTree(
        endMarker ? next : startMarker,
        root,
        endMarker ?? next,
        state,
        updates,
        bypass,
      )
    : 'detached start';
  if (!endMarker && updates && !--updates[3]) updates[4] = undefined;
  if (!failure) return;
  if (!endMarker) abandonDeferredTree(startMarker as Element);
  else if (root) abandonDeferredRange(startMarker as Comment, endMarker);
  throwStreamingError(failure);
}

/**
 * Activate one bounded DOM range while preserving undefined-parent barriers.
 *
 * `root` bounds traversal. `end` is the exclusive marker for a boundary walk
 * and `null` when walking a retained element subtree.
 */
function activateDeferredTree(
  first: Node | null,
  root: Node,
  end: Node | null,
  state: Record<string, unknown> | undefined,
  updates?: PendingBoundaryUpdates,
  bypass?: SpanBypass,
): string | null {
  const count = !!end && updates?.[2]! >= 0;
  let node = first;
  let resumeAfterDeferred: Node | null = null;
  let skipping = false;
  let visited = 0;
  let elements = 0;
  while (node && node !== end) {
    if (visited++ >= MAX_MARKER_SCAN_NODES) return `walk > ${MAX_MARKER_SCAN_NODES}`;
    const isElement = node.nodeType === 1;
    const marked = isElement && (node as Element).hasAttribute(STREAMED_HOST_ATTR);
    if (count && marked) {
      if (updates![2] >= MAX_ELEMENTS_PER_BOUNDARY) return `> ${MAX_ELEMENTS_PER_BOUNDARY} roots`;
      updates![2]++;
    }
    if (skipping && node !== resumeAfterDeferred) {
      node = nextWithinRoot(node, root);
      continue;
    }
    skipping = false;
    if (isElement) {
      if (elements++ >= MAX_ELEMENTS_PER_BOUNDARY) return `> ${MAX_ELEMENTS_PER_BOUNDARY} elements`;
      if (marked) {
        const el = node as Element;
        try {
          const outcome = streamingHooks.p?.[5](el)
            ? ELEMENT_DEFERRED
            : activateMarkedElement(el, state, updates, bypass);
          const err = outcomeFailure(tagOf(el), outcome);
          if (err) return err;
          if (outcome === ELEMENT_DEFERRED) {
            resumeAfterDeferred = nextAfterSubtreeWithin(node, root);
            skipping = true;
          } else if (updates && retainsBoundaryUpdates(el, outcome)) {
            joinBoundaryUpdates(el, updates);
          }
        } catch (error) {
          reportActivationFailure(tagOf(el), error);
        }
      }
    }
    if (updates?.[2]! < 0) updates = undefined;
    node = nextWithinRoot(node, root);
  }
  return end && node !== end ? 'end unreachable' : null;
}

function reportActivationFailure(tag: string, error: unknown): void {
  console.error(
    `[WebUI] streaming: late activation failed for <${tag}>: ${
      streamingErrorMessage(error)
    }`,
  );
}

/** Release one failed root together with the subtree it was gating. */
function abandonDeferredTree(el: Element): void {
  abandonDeferredDescendants(el);
  abandonDeferredElement(el);
}

/** Balance and clear every pending undefined-tag waiter exactly once. */
export function abandonPendingWaiters(): void {
  activationGeneration++;
  streamingHooks.h?.[1]();
  const clear = (el: Element): void => {
    takePending(el);
    abandonDeferredTree(el);
  };
  for (const el of pendingBarrierRoots) clear(el);
  pendingBarrierRoots.clear();
  for (const roots of pendingTagWaiters.values()) {
    for (const el of roots) clear(el);
    settleLateActivation();
  }
  pendingTagWaiters.clear();
  pendingUndefinedRoots = 0;
}

function stashPendingRecord(
  el: Element,
  state: Record<string, unknown> | undefined,
  updates: PendingBoundaryUpdates | undefined,
  bypass: SpanBypass | undefined,
): void {
  pendingRootRecords.set(el, [state, updates, bypass]);
  if (updates) updates[3]++;
}

function takePending(
  el: Element,
): readonly [PendingRootRecord | undefined, PendingBoundaryUpdates | undefined] {
  const record = pendingRootRecords.get(el);
  pendingRootRecords.delete(el);
  const updates = record?.[1];
  if (updates) updates[3]--;
  return [record, updates];
}

function invokeActivationHook(
  el: Element,
  state: Record<string, unknown> | undefined,
  bypass: SpanBypass | undefined,
): number {
  const hook = (el as BoundaryActivatable)[STREAMING_BOUNDARY_ACTIVATE];
  if (typeof hook !== 'function') return ACTIVATION_MISSING_TEMPLATE;
  let outcome: number;
  try {
    outcome = hook.call(
      el,
      state,
      bypass && el.getAttribute(STREAMING_ENCLOSING_SPAN_ATTR) === bypass[0] ? bypass[1] : undefined,
    );
  } catch (error) {
    removeStreamingAttributes(el);
    throw error;
  }
  if (outcome === ACTIVATION_ACTIVATED || outcome === ACTIVATION_STATIC_HOST_OPT_OUT) {
    removeStreamingAttributes(el, 1 satisfies HydrationEvent);
    return outcome;
  }
  return outcome === ACTIVATION_ANCESTOR_BARRIER || outcome === ACTIVATION_MISSING_TEMPLATE
    ? outcome
    : ((invalidActivationOutcome = outcome), ELEMENT_INVALID_OUTCOME);
}

/** Reset retained activation state and invalidate uncancellable waiters. */
export function resetDeferredActivationForTests(): void {
  abandonPendingWaiters();
  templateHostRuntimeRequested = false;
  streamingHooks.h?.[1](true);
}

export function pendingTagWaiterCountForTests(): number {
  return pendingTagWaiters.size;
}

export function pendingUndefinedRootCountForTests(): number {
  return pendingUndefinedRoots;
}

export function pendingBarrierRootCountForTests(): number {
  return pendingBarrierRoots.size;
}

export function elementHasPendingStateForTests(el: Element): boolean {
  return pendingRootRecords.has(el);
}
