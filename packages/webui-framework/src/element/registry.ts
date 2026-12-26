// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Tiny zero-dependency registry shared between `element.ts`, `element/dom.ts`,
 * `static-hosts.ts`, `hydration-completion.ts`, and `streaming-*.ts` so
 * early streaming bootstrap (`startStreaming()`) never pulls in `element.js`.
 */

import type { AotComponentSpec } from './aot-types.js';

/** Registered compiled AOT component specs keyed by custom-element tag name. */
export const aotRegistry = new Map<string, AotComponentSpec>();

/** Authored custom-element constructors awaiting `startRuntime()` or AOT spec arrival. */
export const pendingDefinitions = new Map<string, CustomElementConstructor>();

/** Whether `startRuntime()` has activated the AOT runtime. */
export let aotRuntimeReady = false;

export function setAotRuntimeReady(ready: boolean): void {
  aotRuntimeReady = ready;
}

export function hasPendingDefinition(tag: string): boolean {
  return pendingDefinitions.has(tag);
}
