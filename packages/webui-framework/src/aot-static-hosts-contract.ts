// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Leaf contract bridging `aot-static-hosts.ts` to `aot-element.ts` without
 * increasing `aot.js` static ESM import chain depth.
 */

import type { AotComponentSpec, AotHost } from './aot-types.js';

export interface AotStaticHostBridge {
  readonly Base: CustomElementConstructor;
  define(
    ctor: CustomElementConstructor & { readonly observedAttributes?: readonly string[] },
    tag: string,
    spec: AotComponentSpec,
  ): void;
  mount(host: AotHost, spec: AotComponentSpec, forceSSR: boolean, reconnecting: boolean, useStaticBoot?: boolean): void;
  attrRoot(spec: AotComponentSpec, attrName: string): string | undefined;
  hasPending(tag: string): boolean;
  holdBootstrap(): void;
  setHook(fn: (tag: string, spec: AotComponentSpec) => void): void;
}

export let aotStaticHostBridge: AotStaticHostBridge | undefined;

export function bindAotStaticHostBridge(bridge: AotStaticHostBridge): void {
  aotStaticHostBridge = bridge;
}
