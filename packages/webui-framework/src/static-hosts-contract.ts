// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Leaf contract bridging `aot/static-hosts.ts` to `aot/element.ts` without
 * increasing `aot.js` static ESM import chain depth.
 */

import type { AotComponentSpec, AotHost } from './element/aot-types.js';

export interface AotStaticHostBridge {
  readonly Base: CustomElementConstructor;
  define(
    ctor: CustomElementConstructor & { readonly observedAttributes?: readonly string[] },
    tag: string,
    spec: AotComponentSpec,
  ): void;
  mount(host: AotHost, spec: AotComponentSpec, forceSSR: boolean, reconnecting: boolean): void;
  prime(host: AotHost, spec: AotComponentSpec, boot?: Record<string, unknown>, force?: 1): void;
  attrRoot(spec: AotComponentSpec, attrName: string): string | undefined;
  hasPending(tag: string): boolean;
  setHook(fn: (tag: string, spec: AotComponentSpec) => void): void;
}

export let aotStaticHostBridge: AotStaticHostBridge | undefined;

export function bindAotStaticHostBridge(bridge: AotStaticHostBridge): void {
  aotStaticHostBridge = bridge;
}
