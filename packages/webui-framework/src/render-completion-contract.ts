// Copyright (c) Microsoft Corporation.
// Licensed under the MIT license.

/**
 * Dependency-free contract for optional render-completion observation.
 *
 * Keeps `$whenRendered()` hook registration decoupled from the 6 KB
 * `render-completion.ts` observer implementation so builds that strip
 * `FEATURE_RENDER_COMPLETION` drop `render-completion.ts` completely while
 * still allowing explicit opt-in via `@microsoft/webui-framework/render-completion.js`.
 */

export type WhenRenderedImpl = <T>(
  element: Element,
  unavailable?: string,
  callback?: () => T,
) => Promise<Awaited<T> | undefined | void>;

export let whenRenderedHook: WhenRenderedImpl | undefined;

/** Register the `$whenRendered()` implementation for minimal/opt-in builds. */
export function installWhenRenderedHook(impl: WhenRenderedImpl): void {
  whenRenderedHook = impl;
}
