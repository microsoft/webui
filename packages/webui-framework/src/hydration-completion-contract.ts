// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Lightweight event contract shared between optional runtime producers
 * (streaming boundaries, interaction boundaries, static hosts) and the
 * opt-in `@microsoft/webui-framework/hydration.js` completion module.
 *
 * Kept dependency-free so producers pay near-zero bytes and zero extra
 * waterfall depth when `hydration.js` is not loaded.
 */

/** A streamed boundary was abandoned before hydrating this element. */
export const HYDRATION_ABANDONED = 0 as const;
/** A streaming or static-host element completed its connection/commit step. */
export const HYDRATION_READY = 1 as const;
/** An interaction hydration boundary loader rejected while active. */
export const HYDRATION_INTERACTION_FAILED = 2 as const;
/** An interaction hydration boundary was installed or reinstalled on a root. */
export const HYDRATION_INTERACTION_INSTALLED = 3 as const;
/** An observed no-op static host disconnected from the document. */
export const HYDRATION_DISCONNECTED = 4 as const;

export type HydrationEvent =
  | typeof HYDRATION_ABANDONED
  | typeof HYDRATION_READY
  | typeof HYDRATION_INTERACTION_FAILED
  | typeof HYDRATION_INTERACTION_INSTALLED
  | typeof HYDRATION_DISCONNECTED;

export type HydrationHook = (element: Element, event: HydrationEvent, error?: unknown) => void;

export interface HydrationBridge {
  /** Event handler registered by `hydration.js` to receive `HydrationEvent` notifications from lifecycle producers. */
  _hc?: HydrationHook;
  /** Active interaction-boundary registry published by `interaction-hydration.ts` for nested-boundary isolation. */
  _ib?: WeakMap<Element, unknown>;
  /** Failed interaction-boundary registry published by `interaction-hydration.ts` so late waiters reject after pre-install failures. */
  _if?: WeakMap<Element, { readonly e: unknown }>;
  /** Opt-in `NoopTemplateHost` subclass wrapper registered by `hydration.js` for disconnect cancellation. */
  _hn?: (base: CustomElementConstructor) => CustomElementConstructor;
  /** Flag set by `startRuntime({ staticHosts })` when compiler-owned static host definitions are scheduled. */
  __th?: number;
  /** Tags excluded from compiler-owned static host definition. */
  templateHostExclusions?: ReadonlySet<string>;
}
